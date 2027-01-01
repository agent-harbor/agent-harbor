// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LLM API Proxy - Library usage and test server

// TPWI M16 deliverable 2: the session trust class and the floor that keeps a
// `--session-trust-class` flag from relaxing it under a third-party grant.
use ah_config_types::session_trust::{
    SessionTrustClass, TrustClassRefusal, resolve_session_trust_class,
    third_party_grant_presence_from_env,
};
use axum::body::{Body, Bytes};
use axum::extract::Path;
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::{
    Router,
    routing::{MethodRouter, get, post},
};
use clap::{Parser, Subcommand};
use futures::stream;
use llm_api_proxy::mitm::{MitmCapture, MitmRoute, TlsMitmConfig, TlsMitmProxy, generate_ca};
use llm_api_proxy::notification_socket::QuestionEventData;
use llm_api_proxy::notification_socket::{
    ExpectedEventRequest, NotificationSocketServer, SubAgentBoundaryData,
};
use llm_api_proxy::proxy::ProxyResponse;
use llm_api_proxy::proxy::{ExtendedProviderDefinition, ModelMapping};
use llm_api_proxy::shielding_launch::ShieldingComponents;
use llm_api_proxy::{ExpectedEventData, LlmApiProxy, ProxyConfig};
use std::collections::HashMap;
use std::convert::Infallible;
use std::hash::{Hash, Hasher};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path as FsPath, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex as AsyncMutex, Notify, broadcast};
use tokio_util::task::TaskTracker;
use tower_http::cors::CorsLayer;
use tracing_subscriber::EnvFilter;

const HIDE_PRELOAD_SKIP_COUNT_ENV: &str = "AH_CMDTRACE_HIDE_PRELOAD_SKIP_COUNT";
const RAW_MITM_NOTIFICATION_SUBSCRIBER_TIMEOUT_RECORDED: Duration = Duration::from_secs(15);
const RAW_MITM_NOTIFICATION_SUBSCRIBER_TIMEOUT_STANDALONE: Duration = Duration::from_millis(500);
const RAW_MITM_NOTIFICATION_SUBSCRIBER_POLL_INTERVAL: Duration = Duration::from_millis(25);
const RAW_MITM_SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
/// How long `raw-tls-mitm-launch` waits, after its agent exits and its
/// connections are drained, for the limit recorder's outstanding database writes
/// (Account Limits Dashboard AL2b; [`llm_api_proxy::account_limits::AccountLimitRecorder::drain`]).
/// A write normally takes milliseconds; the bound only keeps a locked or
/// unreachable database from holding the agent's exit.
const RAW_MITM_ACCOUNT_LIMITS_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Type alias for the optional expected event notification sender.
/// When present, handlers will extract tool_use from LLM responses and
/// broadcast them to connected listeners (e.g., the snapshot daemon).
type EventSender = Option<Arc<broadcast::Sender<ExpectedEventRequest>>>;

/// Type alias for the shared sub-agent tracker state.
type SharedSubAgentTracker = Arc<Mutex<HashMap<String, SubAgentTracker>>>;

type CursorFrameSender = futures::channel::mpsc::Sender<Result<Vec<u8>, std::io::Error>>;

#[derive(Clone)]
struct CursorMockState {
    proxy: Arc<tokio::sync::RwLock<LlmApiProxy>>,
    event_tx: EventSender,
    exchanges: Arc<AsyncMutex<HashMap<String, Arc<CursorRunExchange>>>>,
    /// Session-monotonic expected-event index. Cursor opens a FRESH RunSSE
    /// connection per turn (and reconnects after a shell tool, e.g. one that
    /// exits non-zero), so a per-connection counter would reset to 0 mid-session
    /// and the proxy → AHR bridge's `sort_by_key(event_index)` would then
    /// scramble tool ordering. A single monotonic counter across every RunSSE
    /// connection of the session keeps the broadcast order stable.
    event_counter: Arc<std::sync::atomic::AtomicUsize>,
    /// Cursor's conversation blob store traffic (`KvServerMessage` /
    /// `KvClientMessage`). Ids are unique across every RunSSE connection of the
    /// server, so a result is matched by id alone, whatever BidiAppend request
    /// id carries it.
    kv: Arc<CursorKvExchange>,
}

/// The KV requests the mock sent to cursor-agent and the results it answered.
#[derive(Default)]
struct CursorKvExchange {
    next_id: std::sync::atomic::AtomicU32,
    results: AsyncMutex<HashMap<u32, llm_api_proxy::cursor_proto::CursorKvResult>>,
    notify: Notify,
}

#[derive(Default)]
struct CursorRunExchange {
    prompt: AsyncMutex<Option<String>>,
    /// The turn blob ids of the run request's `conversation_state` (empty for
    /// a new conversation).
    conversation_turn_ids: AsyncMutex<Vec<Vec<u8>>>,
    pending_tools: AsyncMutex<HashMap<u32, PendingCursorTool>>,
    write_results: AsyncMutex<HashMap<u32, llm_api_proxy::cursor_proto::CursorWriteResult>>,
    prompt_notify: Notify,
    result_notify: Notify,
}

#[derive(Debug, Clone)]
struct PendingCursorTool {
    event_index: usize,
    tool_call_id: String,
    tool_name: String,
    path: String,
    args: serde_json::Value,
}

impl CursorMockState {
    fn new(proxy: Arc<tokio::sync::RwLock<LlmApiProxy>>, event_tx: EventSender) -> Self {
        Self {
            proxy,
            event_tx,
            exchanges: Arc::new(AsyncMutex::new(HashMap::new())),
            event_counter: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            kv: Arc::new(CursorKvExchange {
                // proto3 leaves a zero id off the wire; start at 1.
                next_id: std::sync::atomic::AtomicU32::new(1),
                ..CursorKvExchange::default()
            }),
        }
    }

    async fn set_conversation_turn_ids(&self, request_id: &str, turn_ids: Vec<Vec<u8>>) {
        let exchange = self.exchange(request_id).await;
        *exchange.conversation_turn_ids.lock().await = turn_ids;
    }

    async fn conversation_turn_ids(&self, request_id: &str) -> Vec<Vec<u8>> {
        self.exchange(request_id).await.conversation_turn_ids.lock().await.clone()
    }

    fn next_kv_id(&self) -> u32 {
        self.kv.next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    async fn record_kv_result(&self, result: llm_api_proxy::cursor_proto::CursorKvResult) {
        self.kv.results.lock().await.insert(result.id, result);
        self.kv.notify.notify_waiters();
    }

    async fn wait_for_kv_result(
        &self,
        id: u32,
        timeout: Duration,
    ) -> Option<llm_api_proxy::cursor_proto::CursorKvResult> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            // Register for the wake-up before checking, so a result recorded
            // between the check and the wait is not missed.
            let notified = self.kv.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(result) = self.kv.results.lock().await.remove(&id) {
                return Some(result);
            }
            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(deadline) => return None,
            }
        }
    }

    async fn exchange(&self, request_id: &str) -> Arc<CursorRunExchange> {
        let mut exchanges = self.exchanges.lock().await;
        exchanges
            .entry(request_id.to_string())
            .or_insert_with(|| Arc::new(CursorRunExchange::default()))
            .clone()
    }

    async fn set_prompt(&self, request_id: &str, prompt: Option<String>) {
        if prompt.as_deref().map(str::trim).unwrap_or("").is_empty() {
            return;
        }
        let exchange = self.exchange(request_id).await;
        *exchange.prompt.lock().await = prompt;
        exchange.prompt_notify.notify_waiters();
    }

    async fn wait_for_prompt(&self, request_id: &str, timeout: Duration) -> Option<String> {
        let exchange = self.exchange(request_id).await;
        loop {
            if let Some(prompt) = exchange.prompt.lock().await.clone() {
                return Some(prompt);
            }
            tokio::select! {
                _ = exchange.prompt_notify.notified() => {}
                _ = tokio::time::sleep(timeout) => return None,
            }
        }
    }

    async fn insert_pending_tool(
        &self,
        request_id: &str,
        command: &llm_api_proxy::cursor_proto::CursorWriteCommand,
        event_index: usize,
    ) {
        let exchange = self.exchange(request_id).await;
        exchange.pending_tools.lock().await.insert(
            command.exec_id,
            PendingCursorTool {
                event_index,
                tool_call_id: command.tool_call_id.clone(),
                tool_name: command.tool_name.clone(),
                path: command.path.clone(),
                args: command.expected_args.clone(),
            },
        );
    }

    async fn record_write_result(
        &self,
        request_id: &str,
        result: llm_api_proxy::cursor_proto::CursorWriteResult,
    ) {
        let (target_request_id, exchange, pending) =
            self.exchange_with_pending_tool(request_id, result.exec_id).await;
        if let Some(pending) = pending.as_ref() {
            maybe_broadcast_cursor_tool_result(
                &target_request_id,
                pending,
                &result,
                &self.event_tx,
            );
        }
        exchange.write_results.lock().await.insert(result.exec_id, result);
        exchange.result_notify.notify_waiters();
    }

    async fn exchange_with_pending_tool(
        &self,
        request_id: &str,
        exec_id: u32,
    ) -> (String, Arc<CursorRunExchange>, Option<PendingCursorTool>) {
        let exchange = self.exchange(request_id).await;
        let exact_pending = {
            let pending_tools = exchange.pending_tools.lock().await;
            pending_tools.get(&exec_id).cloned()
        };
        if let Some(pending) = exact_pending {
            return (request_id.to_string(), exchange, Some(pending));
        }

        let candidates: Vec<(String, Arc<CursorRunExchange>)> = self
            .exchanges
            .lock()
            .await
            .iter()
            .map(|(request_id, exchange)| (request_id.clone(), exchange.clone()))
            .collect();
        for (candidate_id, candidate) in candidates {
            let pending = {
                let pending_tools = candidate.pending_tools.lock().await;
                pending_tools.get(&exec_id).cloned()
            };
            if let Some(pending) = pending {
                tracing::debug!(
                    append_request_id = request_id,
                    run_request_id = candidate_id,
                    exec_id,
                    "Matched Cursor write result to pending Run exchange by exec id"
                );
                return (candidate_id, candidate, Some(pending));
            }
        }

        (request_id.to_string(), exchange, None)
    }

    async fn wait_for_write_result(
        &self,
        request_id: &str,
        exec_id: u32,
        timeout: Duration,
    ) -> Option<llm_api_proxy::cursor_proto::CursorWriteResult> {
        let exchange = self.exchange(request_id).await;
        loop {
            if let Some(result) = exchange.write_results.lock().await.remove(&exec_id) {
                return Some(result);
            }
            tokio::select! {
                _ = exchange.result_notify.notified() => {}
                _ = tokio::time::sleep(timeout) => return None,
            }
        }
    }

    async fn remove_pending_tool(&self, request_id: &str, exec_id: u32) {
        let exchange = self.exchange(request_id).await;
        exchange.pending_tools.lock().await.remove(&exec_id);
    }
}

/// Tracks sub-agent context switches by monitoring system prompt changes.
///
/// When the LLM API proxy detects that a request's system prompt differs from
/// the "main" agent's system prompt (established by the first request), it
/// emits SubAgentBoundary notifications. This enables the session recorder to
/// delineate sub-agent sessions in the observed event timeline.
#[derive(Debug, Clone)]
struct SubAgentTracker {
    /// Hash of the "main" agent's system prompt (first request's system prompt).
    main_system_prompt_hash: Option<u64>,
    /// Hash of the current system prompt (may differ when a sub-agent is active).
    current_system_prompt_hash: Option<u64>,
    /// Whether we are currently in a sub-agent context.
    in_sub_agent: bool,
    /// Counter for generating unique sub-agent IDs.
    sub_agent_counter: u32,
}

impl SubAgentTracker {
    fn new() -> Self {
        Self {
            main_system_prompt_hash: None,
            current_system_prompt_hash: None,
            in_sub_agent: false,
            sub_agent_counter: 0,
        }
    }

    /// Process a system prompt and return a boundary event if the context changed.
    ///
    /// Returns `Some((is_start, sub_agent_id, description))` when a boundary is
    /// detected, or `None` when the prompt is unchanged or this is the first request.
    fn process_system_prompt(
        &mut self,
        system_prompt: Option<&str>,
    ) -> Option<(bool, String, String)> {
        let hash = system_prompt.map(hash_string);

        // First request: establish the main agent's system prompt.
        if self.main_system_prompt_hash.is_none() {
            self.main_system_prompt_hash = hash;
            self.current_system_prompt_hash = hash;
            return None;
        }

        // No change from current prompt.
        if hash == self.current_system_prompt_hash {
            return None;
        }

        self.current_system_prompt_hash = hash;

        if hash != self.main_system_prompt_hash && !self.in_sub_agent {
            // Entering a sub-agent context.
            self.in_sub_agent = true;
            self.sub_agent_counter += 1;
            let sub_agent_id = format!("sub-agent-{}", self.sub_agent_counter);
            let description = system_prompt.unwrap_or("").chars().take(200).collect::<String>();
            Some((true, sub_agent_id, description))
        } else if hash == self.main_system_prompt_hash && self.in_sub_agent {
            // Returning to the main agent.
            self.in_sub_agent = false;
            let sub_agent_id = format!("sub-agent-{}", self.sub_agent_counter);
            Some((false, sub_agent_id, String::new()))
        } else if hash != self.main_system_prompt_hash && self.in_sub_agent {
            // Switching from one sub-agent to another: emit end then start.
            // For simplicity, we only emit the start of the new sub-agent here.
            // The caller can handle paired end+start if needed.
            self.sub_agent_counter += 1;
            let sub_agent_id = format!("sub-agent-{}", self.sub_agent_counter);
            let description = system_prompt.unwrap_or("").chars().take(200).collect::<String>();
            Some((true, sub_agent_id, description))
        } else {
            None
        }
    }
}

/// Compute a simple hash for a string using the default hasher.
fn hash_string(s: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}

/// Extract the system prompt from a JSON request body.
///
/// Handles both API formats:
/// - **Anthropic**: `payload.system` (string or array of content blocks)
/// - **OpenAI**: First message in `payload.messages` with `role: "system"` or `role: "developer"`
fn extract_system_prompt(payload: &serde_json::Value) -> Option<String> {
    // Anthropic format: "system" field at top level
    if let Some(system) = payload.get("system") {
        if let Some(text) = system.as_str() {
            return Some(text.to_string());
        }
        // Array of content blocks
        if let Some(parts) = system.as_array() {
            let mut texts = Vec::new();
            for part in parts {
                if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                    texts.push(text.to_string());
                }
            }
            if !texts.is_empty() {
                return Some(texts.join("\n"));
            }
        }
    }

    // OpenAI format: first message with role "system" or "developer"
    if let Some(messages) = payload.get("messages").and_then(|v| v.as_array()) {
        for message in messages {
            let role = message.get("role").and_then(|r| r.as_str());
            if role == Some("system") || role == Some("developer") {
                if let Some(content) = message.get("content") {
                    if let Some(text) = content.as_str() {
                        return Some(text.to_string());
                    }
                    // Array of content blocks
                    if let Some(parts) = content.as_array() {
                        for part in parts {
                            if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                                return Some(text.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    None
}

/// Check for sub-agent boundaries and broadcast notifications if detected.
///
/// This is called from request handlers when `capture_all_llm_requests` is enabled.
/// It extracts the system prompt from the request, processes it through the tracker,
/// and emits `SubAgentBoundary` notifications when context switches are detected.
fn check_sub_agent_boundary(
    payload: &serde_json::Value,
    session_id: &str,
    tracker_map: &SharedSubAgentTracker,
    tx: &Arc<broadcast::Sender<ExpectedEventRequest>>,
) {
    let system_prompt = extract_system_prompt(payload);

    let boundary = {
        let mut map = tracker_map.lock().unwrap();
        let tracker = map.entry(session_id.to_string()).or_insert_with(SubAgentTracker::new);
        tracker.process_system_prompt(system_prompt.as_deref())
    };

    if let Some((is_start, sub_agent_id, description)) = boundary {
        let now_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);

        let boundary_data = SubAgentBoundaryData {
            session_id: session_id.as_bytes().to_vec(),
            is_start,
            sub_agent_id: sub_agent_id.as_bytes().to_vec(),
            description: description.as_bytes().to_vec(),
            received_at_ns: now_ns,
        };

        tracing::info!(
            "Sub-agent boundary detected: {} (id={}, session={})",
            if is_start { "START" } else { "END" },
            sub_agent_id,
            session_id
        );

        // Send the boundary notification through the broadcast channel.
        let request = ExpectedEventRequest::SubAgentBoundary(boundary_data);
        match tx.send(request) {
            Ok(_) => {
                tracing::debug!(
                    "SubAgentBoundary sent: is_start={}, sub_agent_id={}, description_len={}, session={}",
                    is_start,
                    sub_agent_id,
                    description.len(),
                    session_id
                );
            }
            Err(_) => {
                // No subscribers — not an error
                tracing::debug!(
                    "SubAgentBoundary: no subscribers (is_start={}, sub_agent_id={}, session={})",
                    is_start,
                    sub_agent_id,
                    session_id
                );
            }
        }
    }
}

/// `llm-api-proxy --version`: the version and the source commit
/// ([`llm_api_proxy::build_info`]), so a deployed proxy names its build.
static VERSION_LINE: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| llm_api_proxy::build_info::BuildInfo::current().version_line());

#[derive(Parser)]
#[command(name = "llm-api-proxy")]
#[command(about = "LLM API Proxy for testing and development")]
#[command(version = VERSION_LINE.as_str())]
// The logging flags of the CLI policy (`specs/Logging-Guidelines.md`
// § Command-Line Interface Policy) are global here, so they may follow the
// subcommand (`llm-api-proxy proxy --log-file proxy.log`) as well as precede
// it. `ah` itself, which flattens the same arguments, takes them only before
// its subcommand; `ah_logging::CliLoggingArgs` is left as it is for them.
#[command(mut_arg("log_level", |arg| arg.global(true)))]
#[command(mut_arg("log_format", |arg| arg.global(true)))]
#[command(mut_arg("log_dir", |arg| arg.global(true)))]
#[command(mut_arg("log_file", |arg| arg.global(true)))]
struct Cli {
    /// `--log-level`, `--log-format`, `--log-dir` and `--log-file`, for
    /// every command ([`LogDestination::resolve`], [`log_filter`]).
    #[command(flatten)]
    logging: ah_logging::CliLoggingArgs,

    #[command(subcommand)]
    command: Commands,
}

/// The admin surface of `proxy` and `serve-remote` (`/status`, `/metrics`;
/// `specs/Remote-LLM-Proxy.md` § Observability: the admin surface). Its
/// authentication is separate from every session credential: device tokens
/// and session API keys never open it, and an admin token is refused on the
/// session endpoints.
#[derive(clap::Args, Debug, Clone, Default)]
struct AdminArgs {
    /// How the admin surface authenticates: `disabled` (the default: the
    /// admin routes answer 404), `token-file:<PATH>` (one bearer token in an
    /// owner-only 0600 file), `token-hashes:<PATH>` (`<sha256-hex> <label>`
    /// lines) or `none` (no authentication; use only on a loopback
    /// `--admin-listen` scraped by a local collector).
    #[arg(
        long = "admin-auth",
        value_name = "MODE",
        conflicts_with = "admin_token_file"
    )]
    admin_auth: Option<llm_api_proxy::admin::AdminAuthConfig>,

    /// Same as `--admin-auth token-file:<PATH>`.
    #[arg(long = "admin-token-file", value_name = "PATH")]
    admin_token_file: Option<PathBuf>,

    /// Also serve the admin surface (and nothing else) over plain HTTP on
    /// this address. Needs an enabled `--admin-auth`.
    #[arg(long = "admin-listen", value_name = "ADDR:PORT")]
    admin_listen: Option<SocketAddr>,
}

impl AdminArgs {
    /// The mode the flags name, if any.
    fn auth_config(&self) -> Option<llm_api_proxy::admin::AdminAuthConfig> {
        match (&self.admin_auth, &self.admin_token_file) {
            (Some(config), _) => Some(config.clone()),
            (None, Some(path)) => {
                Some(llm_api_proxy::admin::AdminAuthConfig::TokenFile { path: path.clone() })
            }
            (None, None) => None,
        }
    }
}

/// Load the admin authentication `config` names, refusing an
/// `--admin-listen` the surface is disabled for.
fn load_admin_auth(
    config: &llm_api_proxy::admin::AdminAuthConfig,
    admin_listen: Option<SocketAddr>,
) -> Result<Arc<llm_api_proxy::admin::AdminAuth>, Box<dyn std::error::Error>> {
    let auth = config.load()?;
    if admin_listen.is_some() && !auth.is_enabled() {
        return Err(
            "--admin-listen needs --admin-auth (token-file:<PATH>, token-hashes:<PATH> or \
             none): the admin surface is disabled"
                .into(),
        );
    }
    llm_api_proxy::admin::validate_admin_listen(&auth, admin_listen)
        .map_err(|error| error.to_string())?;
    tracing::info!(
        mode = config.mode_name(),
        admin_listen = ?admin_listen,
        "admin surface (/status, /metrics)"
    );
    Ok(Arc::new(auth))
}

// A clap `Subcommand` parsed exactly once at startup: the size spread between
// the flag-heavy `RawTlsMitmLaunch` variant and the smaller ones is irrelevant
// (no hot-path moves), and boxing individual variants fights the derive.
/// Provider overload absorption knobs shared by the forwarding proxy and the
/// TLS MITM (`specs/Halt-Discovery.md` § "Provider overload absorption").
/// Omitted flags keep [`llm_api_proxy::overload::OverloadPolicy::default`].
#[derive(clap::Args, Debug, Clone, Default)]
struct OverloadArgs {
    /// Cumulative time (ms) one request may be held retrying a provider
    /// overload before the overload is handed to the agent with a
    /// `Retry-After` (default 300000).
    #[arg(long = "overload-retry-budget-ms", value_name = "MS")]
    overload_retry_budget_ms: Option<u64>,

    /// First backoff (ms) between overload retries; it doubles on every
    /// further retry (default 1000).
    #[arg(long = "overload-initial-backoff-ms", value_name = "MS")]
    overload_initial_backoff_ms: Option<u64>,

    /// The agent's stream-idle timeout (ms): an overload hold during which
    /// that timer runs (the Responses WebSocket after `response.create`)
    /// ends `--overload-agent-deadline-margin-ms` before it, whatever the
    /// budget allows. `0` disables that deadline (default 300000, Codex's
    /// measured `stream_idle_timeout_ms`).
    #[arg(long = "overload-agent-stream-idle-ms", value_name = "MS")]
    overload_agent_stream_idle_ms: Option<u64>,

    /// How long before the agent's stream-idle timeout such a hold ends and
    /// the overload is handed to the agent (ms; default 30000).
    #[arg(long = "overload-agent-deadline-margin-ms", value_name = "MS")]
    overload_agent_deadline_margin_ms: Option<u64>,

    /// The longest one agent turn may be held in total across the agent's
    /// re-sends (ms; HD-AREQ7, `[anti_halting.overload_resume] max_hold`):
    /// past it each overload of the turn is handed back at once, so the
    /// recorder's resume schedule takes over. Without this flag the cap a
    /// resuming recorder declared in `AH_OVERLOAD_MAX_TURN_HOLD_MS` applies,
    /// and without either there is none. `0` means none.
    #[arg(long = "overload-max-turn-hold-ms", value_name = "MS")]
    overload_max_turn_hold_ms: Option<u64>,
}

impl OverloadArgs {
    fn policy(&self) -> llm_api_proxy::overload::OverloadPolicy {
        llm_api_proxy::overload::OverloadPolicy::with_overrides(
            self.overload_retry_budget_ms,
            self.overload_initial_backoff_ms,
        )
        .with_agent_timer_overrides(
            self.overload_agent_stream_idle_ms,
            self.overload_agent_deadline_margin_ms,
        )
        .with_max_turn_hold(self.overload_max_turn_hold_ms.or_else(|| {
            llm_api_proxy::overload::declared_max_turn_hold_ms(
                std::env::var_os(ah_domain_types::overload_timing::OVERLOAD_MAX_TURN_HOLD_ENV)
                    .as_deref(),
            )
        }))
    }
}

/// The full LLM traffic capture for the session's AHR file (HD-AREQ5,
/// `specs/Halt-Discovery.md` § "LLM traffic capture in AHR"): the launcher's
/// spelling of `[monitoring] record-llm-traffic-in-ahr` and
/// `llm-traffic-max-bytes`. Shared by the forwarding proxy and the TLS MITM.
#[derive(clap::Args, Debug, Clone, Default)]
struct LlmTrafficArgs {
    /// Publish every request and response, redacted, on the notification
    /// socket for the recorder to keep in the session's AHR file. Refused
    /// under a third-party grant (`ahr_raw_body_capture_forbidden`).
    #[arg(long = "record-llm-traffic-in-ahr")]
    record_llm_traffic_in_ahr: bool,

    /// The most traffic one session may capture (a byte size such as `2GiB`;
    /// default 2 GiB). Past it the capture stops and a notice is recorded.
    #[arg(long = "llm-traffic-max-bytes", value_name = "SIZE")]
    llm_traffic_max_bytes: Option<String>,
}

impl LlmTrafficArgs {
    /// Resolve the flags against the session's trust class, at
    /// config-validation time: a third-party session that asks is refused
    /// with the raw-body rule's error rather than silently not captured.
    fn resolve(
        &self,
        trust: &ah_config_types::session_trust::SessionTrustClass,
    ) -> Result<Option<ah_config_types::monitoring::AhrTrafficCapture>, Box<dyn std::error::Error>>
    {
        ah_config_types::monitoring::AhrTrafficCapture::resolve(
            trust,
            &ah_config_types::monitoring::MonitoringConfig::llm_traffic_request(
                self.record_llm_traffic_in_ahr,
                self.llm_traffic_max_bytes
                    .clone()
                    .map(ah_config_types::monitoring::ByteSize::Text),
            ),
            Some("--record-llm-traffic-in-ahr"),
        )
        .map_err(|refusal| -> Box<dyn std::error::Error> {
            let kind = match refusal {
                ah_config_types::monitoring::AhrTrafficCaptureError::Forbidden(_) => {
                    std::io::ErrorKind::PermissionDenied
                }
                ah_config_types::monitoring::AhrTrafficCaptureError::InvalidMaxBytes(_) => {
                    std::io::ErrorKind::InvalidInput
                }
            };
            Box::new(std::io::Error::new(kind, refusal.to_string()))
        })
    }
}

/// Session silence detection for the recorded session (HD-AREQ2,
/// `specs/Halt-Discovery.md` § "Session silence detection"): the launcher's
/// spelling of `[anti_halting.proxy_silence]`. Shared by the forwarding proxy
/// and the TLS MITM.
///
/// The detector is a **separate opt-in** from the AHR traffic capture
/// ([`LlmTrafficArgs`]): either may be on without the other. It is not a
/// security-critical key — it stores no payload and changes nothing the agent
/// sees — so it needs no policy floor and is passed as configured.
#[derive(clap::Args, Debug, Clone, Default)]
struct ProxySilenceArgs {
    /// Watch the session for silence, raising an incident when no LLM request
    /// has arrived for this long (`250ms`, `5s`, `2m`, `10m`, `1h`; a bare
    /// number is refused, as the configuration key is). Absent: no watch.
    #[arg(long = "proxy-silence-threshold", value_name = "DURATION")]
    proxy_silence_threshold: Option<String>,

    /// What the recorder is asked to do with a silence incident:
    /// `notify` (the default) or `investigate`.
    #[arg(long = "proxy-silence-on", value_name = "ACTION")]
    proxy_silence_on: Option<String>,

    /// Suppress a `turn_ended` silence in an attended session. The proxy
    /// cannot tell; the flag travels with the incident for the recorder,
    /// which owns the session's input stream.
    #[arg(long = "proxy-silence-unattended-only", value_name = "BOOL")]
    proxy_silence_unattended_only: Option<bool>,
}

impl ProxySilenceArgs {
    /// The policy these flags ask for, or `None` when silence detection was
    /// not requested. An unusable value is an error at config-validation
    /// time rather than a silently unwatched session.
    fn policy(
        &self,
    ) -> Result<Option<llm_api_proxy::silence::ProxySilencePolicy>, Box<dyn std::error::Error>>
    {
        let Some(text) = self.proxy_silence_threshold.as_deref() else {
            return Ok(None);
        };
        let threshold = ah_command_trace_server::anti_halting::parse_settings_duration(text)
            .ok_or_else(|| -> Box<dyn std::error::Error> {
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "--proxy-silence-threshold {text:?} needs a unit: write e.g. \"30s\", \
                         \"2m\" or \"10m\""
                    ),
                ))
            })?;
        let on_silence = match self.proxy_silence_on.as_deref() {
            None => llm_api_proxy::silence::OnSilence::default(),
            Some(text) => llm_api_proxy::silence::OnSilence::parse(text).ok_or_else(
                || -> Box<dyn std::error::Error> {
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("--proxy-silence-on {text:?} is not \"notify\" or \"investigate\""),
                    ))
                },
            )?,
        };
        Ok(Some(llm_api_proxy::silence::ProxySilencePolicy {
            threshold,
            on_silence,
            unattended_only: self.proxy_silence_unattended_only.unwrap_or(true),
        }))
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Commands {
    /// Run a proxy server that forwards requests to real LLM APIs
    Proxy {
        /// Port to bind the proxy server to
        #[arg(long, default_value = "18081")]
        port: u16,

        /// Host address to bind the proxy server to
        #[arg(long, default_value = "127.0.0.1")]
        host: String,

        /// Target provider to proxy to (auto-detected from agent-type if not specified)
        #[arg(long)]
        provider: Option<String>,

        /// API key for the target provider
        #[arg(long)]
        api_key: Option<String>,

        /// Path to log request details
        #[arg(long)]
        request_log: Option<PathBuf>,

        /// Include request headers in logs
        #[arg(long)]
        log_headers: bool,

        /// Include request body in logs
        #[arg(long)]
        log_body: bool,

        /// Include responses in logs
        #[arg(long)]
        log_responses: bool,

        /// Minimize JSON logs (default: false, pretty-print by default)
        #[arg(long)]
        minimize_logs: bool,

        /// Unix socket path for sending expected event notifications.
        /// When set, the proxy extracts tool_use blocks from LLM responses
        /// and broadcasts them to connected clients.
        #[arg(long = "notification-socket")]
        notification_socket: Option<PathBuf>,

        /// Comma-separated list of local inference backend URLs.
        /// Enables health checking, model discovery, and session-affinity routing.
        /// Example: --backends http://gpu-001:8000,http://gpu-002:8000
        #[arg(long, value_delimiter = ',')]
        backends: Option<Vec<String>>,

        /// Disable session affinity (consistent hashing) for backend routing.
        #[arg(long)]
        no_session_affinity: bool,

        /// Who may use this proxy's provider key and backends:
        /// `token-file:<PATH>` (one bearer token in an owner-only 0600 file),
        /// `token-hashes:<PATH>` (`<sha256-hex> <label>` lines) or `none` (no
        /// authentication, said by name; loopback `--host` only). A client
        /// presents its token as `Proxy-Authorization: Bearer`,
        /// `Authorization: Bearer` or `x-api-key`. A non-loopback `--host`
        /// needs a token mode: without one the proxy refuses to start.
        #[arg(long = "client-auth", value_name = "MODE")]
        client_auth: Option<llm_api_proxy::client_auth::ClientAuthConfig>,

        /// How long a prepared session may stay unused, in seconds, before
        /// it expires: its key then opens nothing, and the proxy removes it.
        #[arg(
            long = "session-idle-timeout",
            value_name = "SECONDS",
            default_value_t = llm_api_proxy::config::DEFAULT_SESSION_IDLE_TIMEOUT_SECONDS,
            value_parser = clap::value_parser!(u64)
                .range(1..=llm_api_proxy::config::MAX_SESSION_LIMIT_SECONDS)
        )]
        session_idle_timeout: u64,

        /// The longest a prepared session lives from when it was prepared,
        /// in seconds, however busy: past it, its key opens nothing and the
        /// proxy removes it. `/prepare-session` answers with this bound as
        /// `expires_at`.
        #[arg(
            long = "session-max-lifetime",
            value_name = "SECONDS",
            default_value_t = llm_api_proxy::config::DEFAULT_SESSION_MAX_LIFETIME_SECONDS,
            value_parser = clap::value_parser!(u64)
                .range(1..=llm_api_proxy::config::MAX_SESSION_LIMIT_SECONDS)
        )]
        session_max_lifetime: u64,

        /// Capture all LLM API requests/responses (not just tool-bearing ones).
        /// When enabled, sends LlmApiCall notifications for every request,
        /// including thinking, planning, and text-only responses.
        /// Can also be enabled via AH_CAPTURE_ALL_LLM_REQUESTS=1 env var.
        #[arg(long = "capture-all-llm-requests")]
        capture_all_llm_requests: bool,

        #[command(flatten)]
        overload: OverloadArgs,

        #[command(flatten)]
        llm_traffic: LlmTrafficArgs,

        #[command(flatten)]
        proxy_silence: ProxySilenceArgs,

        #[command(flatten)]
        admin: AdminArgs,
    },
    /// Run a narrow raw TLS MITM listener for redirected HTTPS TCP connections.
    RawTlsMitm {
        /// Port to bind the MITM listener to
        #[arg(long, default_value = "18443")]
        port: u16,

        /// Host address to bind the MITM listener to
        #[arg(long, default_value = "127.0.0.1")]
        host: String,

        /// Local CA certificate PEM path. The redirected client must trust this CA explicitly.
        #[arg(long = "ca-cert")]
        ca_cert: PathBuf,

        /// Local CA private key PEM path used to issue the listener certificate.
        #[arg(long = "ca-key")]
        ca_key: PathBuf,

        /// Origin route in HOST=UPSTREAM_BASE_URL[,backend=CUSTOM_BACKEND_BASE_URL] form.
        /// Repeat for multiple hosts. The custom backend receives only known
        /// inference endpoints; non-LLM and unknown requests use the upstream URL.
        #[arg(long = "route", value_name = "HOST=URL[,backend=URL]", action = clap::ArgAction::Append)]
        routes: Vec<String>,

        /// Optional upstream CA certificate PEM path trusted only by the MITM upstream client.
        #[arg(long = "upstream-ca-cert")]
        upstream_ca_cert: Option<PathBuf>,

        /// Advertise only HTTP/1.1 to redirected clients instead of h2 + HTTP/1.1.
        #[arg(long = "disable-http2")]
        disable_http2: bool,

        /// Unix socket path for sending semantic request-capture notifications.
        #[arg(long = "notification-socket")]
        notification_socket: Option<PathBuf>,

        #[command(flatten)]
        overload: OverloadArgs,

        #[command(flatten)]
        question_rewrite: QuestionRewriteCliArgs,
    },
    /// Run the remote LLM proxy service (specs/Remote-LLM-Proxy.md): a TLS-first
    /// listener with a persistent name-constrained CA that authenticates every
    /// request with a device token and intercepts only the provider hosts.
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    ServeRemote {
        #[command(subcommand)]
        action: Option<ServeRemoteAction>,

        #[command(flatten)]
        args: ServeRemoteArgs,
    },
    /// Prototype launcher for one child command under command-trace connect redirection and raw TLS MITM.
    RawTlsMitmLaunch {
        /// Explicit origin IP socket address to redirect, for example 93.184.216.34:443. Repeat for multiple DNS answers.
        #[arg(long = "origin", value_name = "ADDR", action = clap::ArgAction::Append, required_unless_present = "remote_proxy")]
        origins: Vec<SocketAddr>,

        /// Host address to bind the local MITM listener to.
        #[arg(long, default_value = "127.0.0.1")]
        host: String,

        /// Serve the MITM on this inherited file descriptor, a TCP socket
        /// already bound to a loopback address and listening, instead of
        /// binding a listener (`--host` is then unused). The macOS default
        /// sandbox refuses its workload every `bind(2)`, because Seatbelt
        /// cannot confine a bind to loopback, so `ah` binds the listener
        /// outside the profile and hands it down (MACSB-AREQ2,
        /// specs/Sandboxing/Local-Sandboxing-on-macOS.md). Unix only.
        #[arg(long = "listen-fd")]
        listen_fd: Option<i32>,

        /// Output directory for launcher metadata, captures, and child stdout/stderr, and for
        /// the CA certificate when no `--trust-dir` is given. May be an inherited directory
        /// descriptor, `/proc/self/fd/<n>` (Linux; `llm_api_proxy::trust_dir`).
        #[arg(long = "out-dir")]
        out_dir: PathBuf,
        /// The one directory handed to the child: the CA certificate (`ca.pem`), the CA
        /// bundle its trust variables name, and the shims' debug logs
        /// (`AH_RAW_TLS_MITM_OUT_DIR`). Created if missing. Defaults to `--out-dir`;
        /// required when `--out-dir` is an inherited descriptor, which the child cannot open.
        #[arg(long = "trust-dir", conflicts_with = "remote_proxy")]
        trust_dir: Option<PathBuf>,

        /// Origin route in HOST=UPSTREAM_BASE_URL[,backend=CUSTOM_BACKEND_BASE_URL] form.
        /// Repeat for multiple hosts. The custom backend receives only known
        /// inference endpoints; non-LLM and unknown requests use the upstream URL.
        #[arg(long = "route", value_name = "HOST=URL[,backend=URL]", action = clap::ArgAction::Append)]
        routes: Vec<String>,

        /// Optional upstream CA certificate PEM path trusted only by the MITM upstream client.
        #[arg(long = "upstream-ca-cert")]
        upstream_ca_cert: Option<PathBuf>,

        /// Advertise only HTTP/1.1 to redirected clients instead of h2 + HTTP/1.1.
        #[arg(long = "disable-http2")]
        disable_http2: bool,

        /// Unix socket path for sending semantic request-capture notifications.
        #[arg(long = "notification-socket")]
        notification_socket: Option<PathBuf>,

        /// A notification listener the recorder already bound outside the
        /// sandbox: the launch connects to it before starting the child and
        /// delivers the same notifications over that connection, as if the
        /// listener had connected to `--notification-socket`. A launch the
        /// Linux local sandbox runs cannot bind a socket where the recorder
        /// connects (specs/LLM-Request-Capture.md § "The notification sink").
        /// Given without `--notification-socket`, the launch binds no socket
        /// at all and delivers only here: the macOS default sandbox refuses a
        /// sandboxed `bind(2)` (LRC-AREQ6).
        #[arg(long = "notification-sink")]
        notification_sink: Option<PathBuf>,

        /// Path to the command-trace shim library. If omitted, the launcher checks AH_COMMAND_TRACE_SHIM and target/*/deps.
        #[arg(long)]
        shim: Option<PathBuf>,

        /// Path to a Node.js connect-redirect preload. When set, the child is redirected with NODE_OPTIONS instead of LD_PRELOAD/DYLD_INSERT_LIBRARIES.
        #[arg(long = "node-connect-shim")]
        node_connect_shim: Option<PathBuf>,

        /// Override how many macOS exec hops keep the native preload before hiding it from descendants.
        #[arg(long = "native-hide-preload-skip-count")]
        native_hide_preload_skip_count: Option<usize>,

        /// Child environment assignment template. Supports {mitm_addr}, {mitm_host}, {mitm_port}, and {mitm_url}.
        #[arg(long = "child-env-template", value_name = "KEY=VALUE", action = clap::ArgAction::Append)]
        child_env_templates: Vec<String>,

        /// Inject NODE_EXTRA_CA_CERTS pointing at the per-session MITM CA.
        #[arg(long = "inject-node-extra-ca")]
        inject_node_extra_ca: bool,

        /// Inject CURL_CA_BUNDLE and SSL_CERT_FILE pointing at the per-session MITM CA.
        #[arg(long = "inject-curl-ca")]
        inject_curl_ca: bool,

        /// Inject CODEX_CA_CERTIFICATE pointing at the per-session MITM CA.
        #[arg(long = "inject-codex-ca")]
        inject_codex_ca: bool,

        /// Inject GOOSE_CA_CERT_PATH pointing at the per-session MITM CA.
        #[arg(long = "inject-goose-ca")]
        inject_goose_ca: bool,

        /// Inherit child stdio instead of redirecting it to artifact logs.
        #[arg(long = "inherit-child-stdio")]
        inherit_child_stdio: bool,

        /// Strip `AH_CMDTRACE_SKIP_REWRITE` from the launched child's environment.
        /// Emitted by `ah agent start` ONLY for the native-TUI single-wrapper-hop
        /// case (this proxy launches the agent directly): the skip-guard keeps the
        /// proxy's launch of the agent from being re-routed to the remote
        /// command-exec service, while the agent's OWN tool commands must still be
        /// rewritten — so the guard is stripped from the agent child here. NOT set
        /// for the ACP two-hop chain (proxy → acp-client → agent), where the guard
        /// must survive to the acp-client and `spawn_and_initialize` strips it at
        /// the final hop. @spec specs/SSH-Remote-Sessions.md §4.5
        #[arg(long = "strip-cmdtrace-skip-guard")]
        strip_cmdtrace_skip_guard: bool,

        /// Own an in-process server-owned per-command allowlist and populate it
        /// from the model's `tool_use` in the MITM response path (the happens-
        /// before handshake), exporting `AH_CMDTRACE_ALLOWLIST_SOCKET` to the agent
        /// so its command-trace shim routes ONLY its declared tool command to the
        /// remote (retiring route-everything for the native path). Emitted by
        /// `ah agent start` for native agents whose launch machinery must run local
        /// (currently gemini). @spec specs/Proxy-Driven-Command-Routing.md
        #[arg(long = "populate-command-allowlist")]
        populate_command_allowlist: bool,

        /// Outbound Secret Shielding mode (off|on|strict). When not `off`, the
        /// MITM tokenizes known secret values on the request path and rehydrates
        /// placeholders on the response path. Defaults to `off`.
        #[arg(long = "secret-shield-mode", value_name = "off|on|strict")]
        secret_shield_mode: Option<String>,

        /// Explicit secret value to shield. Repeatable. On a command line any
        /// process of the same user can read it, so `ah` uses
        /// `--shield-secrets-file` instead.
        #[arg(long = "shield-secret", value_name = "VALUE", action = clap::ArgAction::Append)]
        shield_secret: Vec<String>,

        /// A file of secret values to shield, a JSON array of strings, read once
        /// at start and removed with its directory: the values never appear on a
        /// command line or in an environment (`shield_secrets_file`).
        #[arg(long = "shield-secrets-file", value_name = "PATH")]
        shield_secrets_file: Option<std::path::PathBuf>,

        /// File/glob to extract known secret values from. Repeatable.
        #[arg(long = "shield-from", value_name = "PATH|GLOB", action = clap::ArgAction::Append)]
        shield_from: Vec<String>,

        /// Environment variable whose value should be shielded. Repeatable.
        #[arg(long = "shield-env", value_name = "NAME", action = clap::ArgAction::Append)]
        shield_env: Vec<String>,

        /// Enable the pattern/entropy backstop that detects undeclared secrets
        /// in outbound bodies (M3). Off by default.
        #[arg(long = "shield-patterns", default_value_t = false)]
        shield_patterns: bool,

        /// A department shield pattern of the session's connectors (Department
        /// SaaS Connectors M7f, decision E). Repeatable; the launcher passes the
        /// union of the effective connectors' `shield_patterns`. Each name must
        /// be in the department registry (`iban`, `routing_number`,
        /// `tax_id_ein_ssn`, `stripe_live_key`, `crm_contact_pii`,
        /// `contract_signatory_pii`): an unknown name refuses the launch before
        /// anything is created. With any pattern the session's shielding is
        /// active and `strict` whatever `--secret-shield-mode` says, and the
        /// detected values are tokenized into the same placeholder map as the
        /// declared secrets. Distinct from the boolean `--shield-patterns`
        /// (the backstop for undeclared secrets).
        #[arg(
            long = "shield-department-pattern",
            value_name = "NAME",
            action = clap::ArgAction::Append
        )]
        shield_department_patterns: Vec<String>,

        /// The session's **trust class** (TPWI M16 deliverable 2).
        ///
        /// `trusted-local` (the default, matching the pre-M16 behaviour) keeps the
        /// reversible response-path un-shield available, so a tool call that
        /// writes a shielded key writes the *real* key.
        /// `third-party-no-store` makes that un-shield **structurally absent**:
        /// `ResponseRehydrator` requires a witness this class cannot produce, so
        /// no rehydrator is built and no code path exists to enable one.
        /// This release refuses a launch of that class: it starts no session
        /// under a third-party grant.
        ///
        /// `ah` emits this flag automatically from the executor-propagated
        /// `AH_THIRD_PARTY_GRANT` marker. Making the class non-overridable — so a
        /// repo config or a stray flag cannot walk it back to `trusted-local` for
        /// a grant session — is TPWI **M17**'s policy-floor deliverable; today an
        /// explicit `--session-trust-class trusted-local` wins, which is disclosed
        /// as an M16 residual rather than smoothed over.
        #[arg(
            long = "session-trust-class",
            value_name = "trusted-local|third-party-no-store"
        )]
        session_trust_class: Option<String>,

        /// Agent slug (`claude-code`, `codex`, …) to stamp on records the MITM
        /// tees into the consolidated `RequestRecorder`. Supplying this enables
        /// the tee; without it the transparent path records nothing (no-op),
        /// leaving existing callers unaffected. The wire cannot infer the agent,
        /// so it is CLI-supplied per the CapturedRequest contract.
        #[arg(long = "agent", value_name = "SLUG")]
        agent: Option<String>,

        /// Agent version to stamp on teed request records. Defaults to empty.
        #[arg(long = "agent-version", value_name = "VERSION")]
        agent_version: Option<String>,

        /// Consolidated request-log sink path for the MITM tee. Defaults to
        /// `<out-dir>/requests.jsonl` when `--agent` is set. Consumed downstream
        /// by `capture-agent-request-fixtures from-log`.
        #[arg(long = "request-log", value_name = "PATH")]
        request_log: Option<PathBuf>,

        /// Write **plaintext** per-exchange request/response artifacts under
        /// `<out-dir>/plaintext/` (TPWI **M20**).
        ///
        /// Off by default, which is what `monitoring.plaintext-artifacts`'s
        /// `AbsentFloor::SafeValueIsTheDefault` has declared since M17 and what
        /// this launcher did **not** do: it passed `Some(out_dir.join("plaintext"))`
        /// unconditionally, so the writer the grant floor pins off was not even
        /// defaulted off.
        ///
        /// Under a third-party grant this flag is **refused**, not ignored, with
        /// the typed `plaintext_writer_forbidden` error — and the refusal is
        /// structural rather than a check on this boolean: the writer's directory
        /// type has no constructor a `third_party_no_store` session can call.
        #[arg(long = "plaintext-artifacts")]
        plaintext_artifacts: bool,

        /// Write each request's whole body to the request log
        /// (`requests.jsonl`), for `capture-agent-request-fixtures from-log`
        /// (`specs/LLM-Request-Capture.md` LRC-AREQ8,
        /// `specs/Agent-Request-Fixtures.md`). Without it the log's lines
        /// carry the request's metadata and no body. Refused under a
        /// third-party grant, like every raw-body sink.
        #[arg(long = "request-fixtures")]
        request_fixtures: bool,

        /// The cap on the `plaintext/` bodies this session's directory keeps
        /// (LRC-AREQ8, `llm-proxy.capture-max-bytes`): past it the oldest
        /// exchanges are evicted first, each logged in
        /// `<out-dir>/body-evictions.ndjson`. Default 2 GiB.
        #[arg(
            long = "capture-dir-max-bytes",
            value_name = "BYTES",
            value_parser = clap::value_parser!(u64).range(1..)
        )]
        capture_dir_max_bytes: Option<u64>,

        /// Route provider requests through a **credential broker process** at
        /// `ip:port` on loopback (TPWI **M20** / M19 residual 1).
        ///
        /// Mutually exclusive with `--credential-broker-dir`, which is the form
        /// that reads the endpoint out of the broker's own handshake file rather
        /// than taking the launcher's word for it.
        ///
        /// This release refuses it (`credential_broker_refused`).
        #[arg(long = "credential-broker", value_name = "IP:PORT")]
        credential_broker: Option<String>,

        /// The credential broker's **handshake directory** (TPWI **M20**).
        ///
        /// The launcher reads `broker.pid` and `broker.endpoint` from it and then
        /// reads the broker's **real uid** from that pid's own
        /// `/proc/<pid>/status`. This is the form a third-party grant requires:
        /// with it, `CredentialIsolationProfile::establish` is handed two uids the
        /// kernel reported rather than two the launcher intended, and the launch
        /// proceeds only if they differ.
        ///
        /// This release refuses it (`credential_broker_refused`).
        #[arg(long = "credential-broker-dir", value_name = "DIR")]
        credential_broker_dir: Option<PathBuf>,

        /// Agent Harbor session every captured LLM request is attributed to
        /// (EP14). Defaults to `AH_SESSION_ID`.
        #[arg(long = "ah-session-id", value_name = "ID", env = "AH_SESSION_ID")]
        ah_session_id: Option<String>,

        /// Agent Harbor task the session belongs to. Defaults to `AH_TASK_ID`.
        #[arg(long = "ah-task-id", value_name = "ID", env = "AH_TASK_ID")]
        ah_task_id: Option<String>,

        /// Credentials account whose credential the agent presents, for plan
        /// attribution of subscription traffic. Defaults to `AH_CREDENTIAL_ACCOUNT`.
        #[arg(
            long = "credential-account",
            value_name = "NAME",
            env = "AH_CREDENTIAL_ACCOUNT"
        )]
        credential_account: Option<String>,

        /// Account credential profile for account-bound header rewriting
        /// (RAR1), as `ID=PATH`. `PATH` is a JSON file
        /// `{"upstream_account_fingerprint": "...", "headers": {"authorization":
        /// "Bearer ...", "chatgpt-account-id": "..."}, "rewrite_only": [...]}`.
        /// While a profile is active, every forwarded request's account-bound
        /// headers (`Authorization`, `x-api-key`, `chatgpt-account-id`,
        /// `OpenAI-Organization`) are replaced with the profile's. Repeatable.
        #[arg(long = "account-credential", value_name = "ID=PATH", action = clap::ArgAction::Append)]
        account_credentials: Vec<String>,

        /// Profile (an `--account-credential` ID) active from the first request.
        #[arg(long = "active-account", value_name = "ID")]
        active_account: Option<String>,

        /// File naming the active profile, re-read on every request, so a driver
        /// can switch accounts between turns. A non-empty file overrides
        /// `--active-account`; an unknown ID fails the request closed.
        #[arg(long = "active-account-file", value_name = "PATH")]
        active_account_file: Option<PathBuf>,

        /// Record every inference exchange, attributed to its credential, in
        /// `<out-dir>/cache-affinity-ledger.jsonl`, and write the per-turn /
        /// per-credential summary to `<out-dir>/cache-affinity-summary.json` when
        /// the child exits (RAR1 prompt-cache account-affinity probe).
        #[arg(long = "cache-affinity-ledger")]
        cache_affinity_ledger: bool,

        /// Record the limit headers of every inference response, attributed to
        /// the credential that served it (the active `--account-credential`
        /// profile, else `--credential-account`), in the Agent Harbor daemon
        /// database at this path (Account Limits Dashboard AL2). Requires
        /// `--account-limits-device-id` and `--account-limits-agent`. A write that
        /// fails is logged at debug level and never affects the request.
        #[arg(long = "account-limits-database", value_name = "PATH")]
        account_limits_database: Option<PathBuf>,

        /// This device's id, stamped on the recorded limit observations.
        #[arg(long = "account-limits-device-id", value_name = "ID")]
        account_limits_device_id: Option<String>,

        /// The agent whose accounts the recorded limit observations name
        /// (`claude`, `codex`, …).
        #[arg(long = "account-limits-agent", value_name = "AGENT")]
        account_limits_agent: Option<String>,

        /// Record the limit observations through the daemon's ingest route
        /// instead of a database (Account Limits Dashboard sink (b), AL2c):
        /// the session listener's URL and the session token are read from
        /// `AH_ACCOUNT_LIMITS_INGEST_URL` and `AH_ACCOUNT_LIMITS_INGEST_TOKEN`
        /// (never from the command line) and removed from the agent's
        /// environment. Requires `--account-limits-device-id` and
        /// `--account-limits-agent`. With `--account-limits-database` as well (a
        /// launch on the host whose daemon answers), the observations go through
        /// the ingest route and the database is only read, through one
        /// read-only connection.
        /// Without the two variables nothing is recorded.
        #[arg(long = "account-limits-ingest")]
        account_limits_ingest: bool,

        /// Record the organization refusal the session's account's own
        /// provider answers its login with (its organization turned off the
        /// agent's subscription access) in the launch health file of the
        /// credential store at this directory, so the launcher's selection
        /// excludes the account (`specs/Credentials-Management.md` § Accounts
        /// their organization refuses). The account is `--credential-account`,
        /// of the agent `--account-health-agent` (else `--account-limits-agent`)
        /// names. A write that fails is logged and never affects the request.
        #[arg(
            long = "account-health-dir",
            value_name = "PATH",
            conflicts_with = "organization_refusal_marker"
        )]
        account_health_dir: Option<PathBuf>,

        /// The agent whose accounts `--account-health-dir` and
        /// `--organization-refusal-marker` record refusals for (`claude`, …);
        /// defaults to `--account-limits-agent`.
        #[arg(long = "account-health-agent", value_name = "AGENT")]
        account_health_agent: Option<String>,

        /// A sandboxed session's form of `--account-health-dir`: write the
        /// organization refusal as a marker (`organization-refusal.json`) in
        /// `--out-dir`, which the next local launch imports.
        #[arg(long = "organization-refusal-marker")]
        organization_refusal_marker: bool,

        /// Collection mode for `AGENT` (`claude`, `codex` or `gemini`;
        /// Account Limits Dashboard AL19): the MITM forwards only that agent's
        /// allow-list of non-inference requests (its usage call) and answers
        /// every other request, and every `CONNECT` to a host it does not
        /// intercept, locally with `403`, never contacting the provider.
        /// Refusals are counted by host and path template in
        /// `<out-dir>/collection-refused.json`. Used by the account-limits
        /// agent-screen collector; an agent without an allow-list is refused.
        #[arg(long = "collection-mode", value_name = "AGENT")]
        collection_mode: Option<String>,

        /// The session's first-response `ah agent notifications` bootstrap (Agent
        /// Notification Channel M9), as the JSON of a
        /// `MonitorBootstrapSpec` the launcher resolved from the agent's
        /// capability record. The session's first qualifying Anthropic Messages
        /// request is then answered with the synthesized monitor-launch turn,
        /// recorded in the spec's ledger (default
        /// `<out-dir>/synthesized-turns.jsonl`). A spec that does not parse or
        /// validate is logged and ignored: the session runs unbootstrapped.
        #[arg(long = "monitor-bootstrap", value_name = "JSON")]
        monitor_bootstrap: Option<String>,

        /// The session's agent overload timing (HD-AREQ7), as the JSON of an
        /// `AgentOverloadTimingSpec` the launcher resolved from the agent
        /// capability record for the agent version it probed. On the
        /// Responses WebSocket the overload hold then ends a margin before
        /// the record's stream-idle timer, for a connection whose
        /// `User-Agent` names a version the record measured. A spec that
        /// does not parse or validate is logged and ignored, and so is the
        /// record for any other version: the hold keeps the configured
        /// deadline (`--overload-agent-stream-idle-ms`).
        #[arg(long = "agent-overload-timing", value_name = "JSON")]
        agent_overload_timing: Option<String>,

        /// The Manager proxy-fed baseline's feed stage (`FM-AREQ36`;
        /// specs/Active-Proxy.md § "Journal-feed turns"), as the JSON of a
        /// `ManagerFeedSpec` the Manager host resolved for this launch. A
        /// baseline's own journal-feed turns are then answered with the fixed
        /// reply and recorded in `<out-dir>/synthesized-turns.jsonl`; a fork's
        /// first turn advances the baseline's cache record in the spec's
        /// `state_dir`. Unlike `--monitor-bootstrap`, a spec that does not
        /// parse or validate fails the launch: a baseline without its feed
        /// stage would put model turns into the baseline.
        #[arg(long = "manager-feed", value_name = "JSON")]
        manager_feed: Option<String>,

        /// The Manager forks' prefix-normalization stage (`FM-AREQ37`;
        /// specs/Active-Proxy.md § "Prefix normalization (Manager forks)"),
        /// as the JSON of a `PrefixNormalizationSpec` the Manager host
        /// resolved for this launch (e.g. `{"rules":["agy_conversation_id",
        /// "agy_fork_notice"]}`). The rules it names then rewrite the
        /// session's requests before they are forwarded, each rewrite
        /// recorded in `<out-dir>/synthesized-turns.jsonl`. A spec that does
        /// not parse or validate fails the launch: a Manager agent launched
        /// without its stage would write its forks' prefixes again on every
        /// event.
        #[arg(long = "prefix-normalization", value_name = "JSON")]
        prefix_normalization: Option<String>,

        /// The session's Active Proxy response note (Agent Notification
        /// Channel M5, the `proxy-inject` tier), as the JSON of a
        /// `ProxyNoteSpec` the launcher resolved from the agent's capability
        /// record. Inference responses then carry the session's queued events
        /// as an Agent Harbor note at a structured-item boundary, each note
        /// recorded in the spec's ledger (default
        /// `<out-dir>/synthesized-turns.jsonl`). A spec that does not parse or
        /// validate is logged and ignored: the session runs without notes.
        #[arg(long = "proxy-note", value_name = "JSON")]
        proxy_note: Option<String>,

        /// The session's Shared Agent Configuration proxy delivery
        /// (`specs/Shared-Agent-Configuration/Proxy-Delivery.md`, SAC-M16),
        /// as the JSON of a `ProxyDeliverySpec` the launcher resolved from
        /// the agent-config plan: Antigravity CLI's `listExperiments` answers
        /// are then relayed with `enable-customization-kind-rule` turned on,
        /// each edit recorded in the spec's ledger (default
        /// `<out-dir>/synthesized-turns.jsonl`). A spec that does not parse
        /// or validate is logged and ignored: no response is edited.
        #[arg(long = "agent-config-delivery", value_name = "JSON")]
        agent_config_delivery: Option<String>,

        #[command(flatten)]
        question_rewrite: QuestionRewriteCliArgs,

        /// Device relay mode (specs/Remote-LLM-Proxy.md, decision Q6): instead
        /// of a local MITM with its own CA, bind a loopback relay the agent
        /// reaches through `HTTPS_PROXY`, forward provider-host `CONNECT`s to
        /// this remote proxy (`https://` origin) with the device credential,
        /// and tunnel every other target locally. The trust variables point at
        /// `--remote-proxy-ca`. Every local-interception option is refused
        /// with it. `--notification-socket` and `--notification-sink` are
        /// not interception: with them the relay reports the session's
        /// traffic sources to its recorder (specs/LLM-Traffic-Sources.md).
        #[arg(
            long = "remote-proxy",
            value_name = "URL",
            requires_all = ["remote_proxy_ca", "remote_proxy_ca_sha256", "remote_proxy_credential_fifo"],
            conflicts_with_all = [
                "origins", "routes", "upstream_ca_cert", "disable_http2",
                "shim", "node_connect_shim", "native_hide_preload_skip_count",
                "populate_command_allowlist", "secret_shield_mode", "shield_secret",
                "shield_secrets_file", "shield_from", "shield_env", "shield_department_patterns",
                "agent", "agent_version", "request_log", "plaintext_artifacts",
                "request_fixtures", "capture_dir_max_bytes",
                "credential_broker", "credential_broker_dir", "account_credentials",
                "active_account", "active_account_file", "cache_affinity_ledger",
                "account_limits_database", "account_limits_device_id", "account_limits_agent",
                "account_limits_ingest", "account_health_dir", "account_health_agent",
                "organization_refusal_marker", "monitor_bootstrap", "manager_feed",
                "prefix_normalization", "proxy_note", "agent_config_delivery",
                "rewrite_sync_questions", "collection_mode",
            ]
        )]
        remote_proxy: Option<String>,

        /// The remote proxy's CA certificate, already verified by the
        /// launcher against the server's fingerprint report.
        #[arg(
            long = "remote-proxy-ca",
            value_name = "PEM",
            requires = "remote_proxy"
        )]
        remote_proxy_ca: Option<PathBuf>,

        /// The verified fingerprint (SHA-256 of the DER) of
        /// `--remote-proxy-ca`; the file is re-checked against it.
        #[arg(
            long = "remote-proxy-ca-sha256",
            value_name = "HEX",
            requires = "remote_proxy"
        )]
        remote_proxy_ca_sha256: Option<String>,

        /// A named pipe the launcher filled with the device credential as one
        /// JSON line (`{"capture_session_id", "token"}`); it is drained and
        /// unlinked before the agent starts. The credential is never taken from
        /// the command line or the environment, which every process of the same
        /// user can read. On Windows it is the name of the owner-only named pipe
        /// `ah` serves the line on (`\\.\pipe\agent-harbor-relay-credential-…`,
        /// decision Q97).
        #[arg(
            long = "remote-proxy-credential-fifo",
            value_name = "PATH",
            requires = "remote_proxy"
        )]
        remote_proxy_credential_fifo: Option<PathBuf>,

        /// The launch's capture-session replay: the JSON body `ah` opened the
        /// capture session with and the placeholder descriptor the proxy
        /// answered (`{"request", "placeholder"}`). The relay sends the request
        /// again to open a new session when the remote proxy closes or no
        /// longer knows the one on the credential pipe (LRC-AREQ5 of `specs/LLM-Request-Capture.md`).
        /// Read once, before the agent starts; it holds no secret. Without it
        /// the relay keeps presenting the closed session.
        #[arg(
            long = "remote-proxy-capture-session-request",
            value_name = "FILE",
            requires = "remote_proxy"
        )]
        remote_proxy_capture_session_request: Option<PathBuf>,

        /// Open the TCP connection to the remote proxy at this address
        /// (`IP:PORT`) instead of the `--remote-proxy` URL's host and port.
        /// The TLS handshake still verifies the URL's host against
        /// `--remote-proxy-ca`, so only the route changes. `ah` sets it when
        /// the relay runs in a Linux namespace sandbox: to the sandbox's
        /// gateway address for a proxy on the host's loopback, and to the
        /// address the host resolved the proxy's name to otherwise, which the
        /// sandbox's own resolver may not see (decision Q93).
        #[arg(
            long = "remote-proxy-dial",
            value_name = "ADDR",
            requires = "remote_proxy"
        )]
        remote_proxy_dial: Option<SocketAddr>,

        /// A session-scoped host the session's placeholder login needs
        /// (repeatable): Google's token endpoint and identity host for an agy
        /// Google login the proxy serves (decision Q32). Without it the relay
        /// tunnels those hosts locally like any other, so the agent's
        /// processes reach Google with the device's own credentials. A name
        /// outside the session-scoped set is refused.
        #[arg(
            long = "remote-proxy-session-host",
            value_name = "HOST",
            action = clap::ArgAction::Append,
            requires = "remote_proxy"
        )]
        remote_proxy_session_hosts: Vec<String>,

        /// Run the session's credential shim
        /// (specs/3rd-Party-Agents/Credential-Switching-Shim.md) beside the
        /// agent, rooted at this directory: the agent's configuration root
        /// (its session home, Goose's session `GOOSE_PATH_ROOT`, grok's
        /// session `GROK_HOME` or Claude Code's secure-storage directory). The shim
        /// writes the native login the remote proxy orders on its own link to
        /// the proxy; its key comes on the credential pipe
        /// (`credential_shim_key`). `ah agent start` sets it only when the
        /// agent's measured strategy writes a native login.
        #[arg(
            long = "remote-proxy-credential-shim-root",
            value_name = "DIR",
            requires_all = [
                "remote_proxy",
                "remote_proxy_credential_shim_layout",
                "remote_proxy_credential_shim_agent",
                "remote_proxy_credential_shim_version",
            ]
        )]
        remote_proxy_credential_shim_root: Option<PathBuf>,

        /// What `--remote-proxy-credential-shim-root` is: `home` (the
        /// session home), `goose-path-root` (Goose's `GOOSE_PATH_ROOT`),
        /// `grok-home` (grok's `GROK_HOME`) or `claude-secure-storage`
        /// (Claude Code's `CLAUDE_SECURESTORAGE_CONFIG_DIR`).
        #[arg(
            long = "remote-proxy-credential-shim-layout",
            value_name = "LAYOUT",
            requires = "remote_proxy_credential_shim_root"
        )]
        remote_proxy_credential_shim_layout: Option<String>,

        /// The agent the credential shim runs beside.
        #[arg(
            long = "remote-proxy-credential-shim-agent",
            value_name = "AGENT",
            requires = "remote_proxy_credential_shim_root"
        )]
        remote_proxy_credential_shim_agent: Option<String>,

        /// The version that agent reported to the launch.
        #[arg(
            long = "remote-proxy-credential-shim-version",
            value_name = "VERSION",
            requires = "remote_proxy_credential_shim_root"
        )]
        remote_proxy_credential_shim_version: Option<String>,

        /// The local proxy's persistent device CA directory (`ca.pem`,
        /// `ca.json`; the key is in the OS secret store), on macOS
        /// (`specs/Remote-LLM-Proxy-Trust.md` § CA trust and key custody).
        /// When the CA loads and permits every routed host, the listener signs
        /// with it, so agents that verify only against the system trust settings
        /// (Go agents) accept the interception. A CA that does not permit every
        /// routed host gives way to a per-session CA, and so does one whose key
        /// this process cannot read; one whose handed-over key
        /// (`--device-ca-key-fifo`) does not load refuses the launch before the
        /// agent starts (decision Q108). The device CA is never created or
        /// modified here.
        #[arg(
            long = "device-ca-dir",
            value_name = "DIR",
            conflicts_with = "remote_proxy"
        )]
        device_ca_dir: Option<PathBuf>,

        /// The pipe on which `ah` hands over the device CA's key, read from
        /// the Keychain by `ah` itself (decision Q108,
        /// `specs/Remote-LLM-Proxy-Trust.md` § Keychain access after an
        /// upgrade). Without it the key is read from the OS secret store by
        /// this process.
        #[arg(
            long = "device-ca-key-fifo",
            value_name = "PATH",
            requires = "device_ca_dir"
        )]
        device_ca_key_fifo: Option<PathBuf>,

        #[command(flatten)]
        overload: OverloadArgs,

        #[command(flatten)]
        llm_traffic: LlmTrafficArgs,

        #[command(flatten)]
        proxy_silence: ProxySilenceArgs,

        /// Child command and arguments. Use `--` before the child command.
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Inspect a remote proxy's cold-cache account ledger offline
    /// (`specs/Loss-Metrics.md` LOSS-AREQ4).
    ColdCacheLedger {
        #[command(subcommand)]
        action: ColdCacheLedgerAction,
    },
    /// Serve the deterministic multi-tenant prompt-cache provider simulator
    /// (RAR1): per-credential cache partitions, `403 AccountMismatch` on
    /// inconsistent account headers, TTL expiry on a virtual clock.
    AccountCacheSimulator {
        /// Simulator configuration JSON (`SimulatorConfig`).
        #[arg(long = "config", value_name = "PATH")]
        config: PathBuf,

        /// Address to bind; port 0 asks the kernel for one.
        #[arg(long, default_value = "127.0.0.1:0")]
        listen: SocketAddr,

        /// File the bound `http://IP:PORT` base URL is written to once serving.
        #[arg(long = "ready-file", value_name = "PATH")]
        ready_file: Option<PathBuf>,
    },
    /// Run the **credential broker process** (TPWI **M20** / M19 residual 1).
    /// This release refuses it (`credential_broker_refused`).
    ///
    /// Intended to be started by a privileged launcher under a **dedicated service
    /// account**, before the agent session. It hardens itself
    /// (`setrlimit(RLIMIT_CORE, 0)` + `prctl(PR_SET_DUMPABLE, 0)`) **before** it
    /// reads the credential, binds one loopback TCP port, publishes its pid and
    /// endpoint, and serves exactly one operation:
    /// `BrokerOperation::ForwardProviderRequest`. Every destination decision is
    /// `ah_credential_broker`'s, unchanged from M18.
    ///
    /// Unix-only, because the isolation mechanism is.
    #[cfg(unix)]
    CredentialBrokerServe {
        /// The handshake directory. Must be writable by the broker's uid and
        /// traversable by the agent's, because the launcher reads `broker.pid`
        /// from it. The admin socket lives in a `0700` subdirectory of it.
        #[arg(long = "dir", value_name = "DIR")]
        dir: PathBuf,

        /// Address to bind. Must be loopback; port 0 asks the kernel for one and
        /// the bound port is what goes into `broker.endpoint`.
        #[arg(long = "listen", value_name = "IP:PORT", default_value = "127.0.0.1:0")]
        listen: String,

        /// The file the provider credential is read from. It is zeroed over and
        /// unlinked immediately after the read.
        ///
        /// A file and not an environment variable: `/proc/<pid>/environ` reports
        /// the environment block as it was at `exec`, so `remove_var` does not
        /// remove a secret from it and the scrub would read as defence without
        /// being any.
        #[arg(long = "secret-file", value_name = "PATH")]
        secret_file: PathBuf,

        /// Extra trust root for the provider hop.
        #[arg(long = "upstream-ca-cert", value_name = "PATH")]
        upstream_ca_cert: Option<PathBuf>,

        /// A loopback HTTP **CONNECT proxy** for the provider hop.
        ///
        /// The mechanism an operator behind a corporate proxy needs, and the only
        /// reachability knob this daemon has. The TLS session runs end to end
        /// through the tunnel, so the certificate is still validated for the
        /// provider's own name under the configured trust root and the proxy
        /// cannot read the credential. Must be `http://` on a loopback IP with a
        /// port; anything else is refused.
        #[arg(long = "upstream-proxy", value_name = "http://IP:PORT")]
        upstream_proxy: Option<String>,
    },
    /// Run a test server for integration testing
    TestServer {
        /// Port to bind the test server to
        #[arg(long, default_value = "18081")]
        port: u16,

        /// Host address to bind the test server to
        #[arg(long, default_value = "127.0.0.1")]
        host: String,

        /// Scenario file to use for mock responses
        #[arg(long)]
        scenario_file: PathBuf,

        /// Agent type (affects API format expectations)
        #[arg(long, default_value = "codex")]
        agent_type: String,

        /// Agent version string
        #[arg(long, default_value = "unknown")]
        agent_version: String,

        /// Enable strict tools validation
        #[arg(long)]
        strict_tools_validation: bool,

        /// Backend API style for cross-style translation testing
        /// Valid values: "openai", "anthropic"
        /// If specified, the mock backend will respond in this format
        #[arg(long)]
        backend_style: Option<String>,

        /// Path to log request details
        #[arg(long)]
        request_log: Option<PathBuf>,

        /// Include request headers in logs
        #[arg(long)]
        log_headers: bool,

        /// Include request body in logs
        #[arg(long)]
        log_body: bool,

        /// Include responses in logs
        #[arg(long)]
        log_responses: bool,

        /// Minimize JSON logs (default: false, pretty-print by default)
        #[arg(long)]
        minimize_logs: bool,

        /// Symbols for scenario rule evaluation (KEY=VAL). Repeatable.
        #[arg(long = "scenario-define", value_name = "KEY=VAL", action = clap::ArgAction::Append)]
        scenario_defines: Vec<String>,

        /// A file holding one JSON object whose values `${var:NAME}`
        /// placeholders read, each time a response that uses one is served
        /// (Scenario-Format.md "Runtime Placeholders"). A test writes a value
        /// it learns after the agent started; until then the turn that needs
        /// it is answered with a retryable error.
        #[arg(long = "scenario-vars", value_name = "FILE")]
        scenario_vars: Option<PathBuf>,

        /// A model id the server's model catalog (`GET /models`) lists after
        /// its default model, so a client that only runs a model its
        /// catalog offers can be given that model (Scenario-Format.md
        /// "Model catalog"). Repeatable.
        #[arg(long = "catalog-model", value_name = "ID", action = clap::ArgAction::Append)]
        catalog_models: Vec<String>,

        /// An experiment flag of the `listExperiments` answer the server
        /// gives Antigravity CLI (`--agent-type agy`), as `NAME=true` or
        /// `NAME=false`. Each one replaces the flag of that name in the
        /// default answer ([`ANTIGRAVITY_EXPERIMENT_FLAGS`]) or is added to
        /// it, so `enable-customization-kind-rule=false` answers the rule
        /// flag off (Scenario-Format.md "Antigravity CLI's experiment
        /// flags"). Repeatable.
        #[arg(
            long = "antigravity-experiment-flag",
            value_name = "NAME=BOOL",
            value_parser = parse_antigravity_experiment_flag,
            action = clap::ArgAction::Append
        )]
        antigravity_experiment_flags: Vec<(String, bool)>,

        /// Unix socket path for sending expected event notifications.
        /// When set, the test server extracts tool_use blocks from LLM responses
        /// and broadcasts them to connected clients (e.g., the recorder).
        #[arg(long = "notification-socket")]
        notification_socket: Option<PathBuf>,
    },
}

/// The `--shield-secrets-file` path in a command line that did not parse, when
/// it names a file in a directory `ah` made for one
/// ([`llm_api_proxy::secret_shielding::SECRETS_FILE_DIR_PREFIX`]). Only such a
/// file is removed: a command line that did not parse may not mean what its
/// words say, and a file the operator named by hand is theirs.
fn unparsed_shield_secrets_file(
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> Option<PathBuf> {
    let mut args = args.into_iter();
    let mut found = None;
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        if arg == "--shield-secrets-file" {
            found = args.next().map(PathBuf::from);
        } else if let Some(value) =
            arg.to_str().and_then(|arg| arg.strip_prefix("--shield-secrets-file="))
        {
            found = Some(PathBuf::from(value));
        }
    }
    found.filter(|path| {
        path.parent()
            .and_then(|dir| dir.file_name())
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.starts_with(llm_api_proxy::secret_shielding::SECRETS_FILE_DIR_PREFIX)
            })
    })
}

fn remove_unparsed_shield_secrets_file(args: impl IntoIterator<Item = std::ffi::OsString>) {
    if let Some(path) = unparsed_shield_secrets_file(args) {
        if let Err(error) = llm_api_proxy::secret_shielding::remove_secrets_file(&path) {
            // The command line did not parse, so logging is not set up: the
            // failure goes to stderr, through `Write` so that a closed stderr is
            // not a panic (specs/Logging-Guidelines.md).
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr().lock(), "llm-api-proxy: {error}");
        }
    }
}

/// Runtime workers for `raw-tls-mitm-launch`, the per-session capture
/// wrapper. A host runs one per session, tens to a hundred of them, and each
/// relays one agent's traffic: two workers carry that, while one per CPU
/// gave every idle session's wrapper 32+ parked threads that inflate the
/// host's thread count for everything that walks `/proc` (AD-AREQ9, finding
/// R7; `specs/Auto-Daemonization.md` § Work that runs once per host).
const RAW_MITM_LAUNCH_WORKER_THREADS: usize = 2;

/// Overrides the runtime's worker count (a positive integer) for every
/// subcommand: the fallback that restores a worker per CPU on a host where
/// [`RAW_MITM_LAUNCH_WORKER_THREADS`] proves too few, without a new build.
const WORKER_THREADS_ENV: &str = "AH_LLM_API_PROXY_WORKER_THREADS";

/// The runtime's worker count for `command`: `None` is tokio's default of
/// one per CPU, which the long-lived `proxy` and `serve-remote` servers
/// keep, since they serve many sessions. A `WORKER_THREADS_ENV` value that
/// is not a positive integer is ignored, with a warning.
fn runtime_worker_threads(command: &Commands, env_value: Option<&str>) -> Option<usize> {
    if let Some(value) = env_value {
        match value.trim().parse::<usize>() {
            Ok(workers) if workers > 0 => return Some(workers),
            _ => say_before_the_agent_starts(&format!(
                "ignoring {WORKER_THREADS_ENV}={value:?}: not a positive integer"
            )),
        }
    }
    matches!(command, Commands::RawTlsMitmLaunch { .. }).then_some(RAW_MITM_LAUNCH_WORKER_THREADS)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            // `ah` wrote a secrets file for `--shield-secrets-file` that this
            // process was to take; it exits before taking it, so it removes it
            // here, or the values would stay on disk.
            remove_unparsed_shield_secrets_file(std::env::args_os());
            error.exit();
        }
    };
    let env_workers = std::env::var(WORKER_THREADS_ENV).ok();
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    runtime.enable_all();
    if let Some(workers) = runtime_worker_threads(&cli.command, env_workers.as_deref()) {
        runtime.worker_threads(workers);
    }
    runtime.build()?.block_on(run(cli))
}

async fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    // Kept alive until the process ends; the launches below drop it before
    // `process::exit`, which runs no destructor, so the file gets their last
    // records.
    let logging_guard = init_logging(&cli);
    // SDS3: this proxy runs outside an agent's sandbox and opens the daemon's
    // `daemon.sqlite` (limit observations, the account ledger, the session
    // queue). The `ah_local_db` openers load the daemon key themselves when
    // the file is encrypted (an existing key only: this binary does not read
    // `[history] key-storage`); the notification store's own pool is keyed
    // the same way through its connect hook.
    ah_notification_routing::store::install_sqlite_connect_hook(
        ah_local_db::daemon_db_key::key_sqlite_connect_options_or_log,
    );

    match cli.command {
        Commands::Proxy {
            port,
            host,
            provider,
            api_key,
            request_log,
            log_headers,
            log_body,
            log_responses,
            minimize_logs,
            notification_socket,
            backends,
            no_session_affinity,
            client_auth,
            session_idle_timeout,
            session_max_lifetime,
            capture_all_llm_requests,
            overload,
            llm_traffic,
            proxy_silence,
            admin,
        } => {
            run_proxy_server(
                port,
                host,
                provider,
                api_key,
                request_log,
                log_headers,
                log_body,
                log_responses,
                minimize_logs,
                notification_socket,
                backends,
                no_session_affinity,
                client_auth,
                session_idle_timeout,
                session_max_lifetime,
                capture_all_llm_requests,
                overload.policy(),
                llm_traffic,
                proxy_silence,
                admin,
            )
            .await?;
        }
        Commands::RawTlsMitm {
            port,
            host,
            ca_cert,
            ca_key,
            routes,
            upstream_ca_cert,
            disable_http2,
            notification_socket,
            overload,
            question_rewrite,
        } => {
            run_raw_tls_mitm(RawTlsMitmRunConfig {
                port,
                host,
                ca_cert,
                ca_key,
                route_args: routes,
                upstream_ca_cert,
                enable_http2: !disable_http2,
                notification_socket,
                overload: overload.policy(),
                question_rewrite,
            })
            .await?;
        }
        Commands::ServeRemote { action, args } => match action {
            Some(ServeRemoteAction::RotateCa {
                state_dir,
                public_names,
            }) => run_rotate_ca(state_dir, public_names)?,
            None => run_serve_remote(args).await?,
        },
        Commands::RawTlsMitmLaunch {
            origins,
            host,
            listen_fd,
            out_dir,
            trust_dir,
            routes,
            upstream_ca_cert,
            disable_http2,
            notification_socket,
            notification_sink,
            shim,
            node_connect_shim,
            native_hide_preload_skip_count,
            child_env_templates,
            inject_node_extra_ca,
            inject_curl_ca,
            inject_codex_ca,
            inject_goose_ca,
            inherit_child_stdio,
            strip_cmdtrace_skip_guard,
            populate_command_allowlist,
            secret_shield_mode,
            shield_secret,
            shield_secrets_file,
            shield_from,
            shield_env,
            shield_patterns,
            shield_department_patterns,
            session_trust_class,
            agent,
            agent_version,
            request_log,
            plaintext_artifacts,
            request_fixtures,
            capture_dir_max_bytes,
            credential_broker,
            credential_broker_dir,
            ah_session_id,
            ah_task_id,
            credential_account,
            account_credentials,
            active_account,
            active_account_file,
            cache_affinity_ledger,
            account_limits_database,
            account_limits_device_id,
            account_limits_agent,
            account_limits_ingest,
            account_health_dir,
            account_health_agent,
            organization_refusal_marker,
            collection_mode,
            monitor_bootstrap,
            agent_overload_timing,
            manager_feed,
            prefix_normalization,
            proxy_note,
            agent_config_delivery,
            question_rewrite,
            remote_proxy,
            remote_proxy_ca,
            remote_proxy_ca_sha256,
            remote_proxy_credential_fifo,
            remote_proxy_capture_session_request,
            remote_proxy_dial,
            remote_proxy_session_hosts,
            remote_proxy_credential_shim_root,
            remote_proxy_credential_shim_layout,
            remote_proxy_credential_shim_agent,
            remote_proxy_credential_shim_version,
            device_ca_dir,
            device_ca_key_fifo,
            command,
            overload,
            llm_traffic,
            proxy_silence,
        } => {
            if let Some(remote_proxy) = remote_proxy {
                // The relay launch hands its child the out-dir by name, so the
                // out-dir is a path here, never a descriptor
                // (`llm_api_proxy::trust_dir`).
                if llm_api_proxy::trust_dir::names_a_descriptor(&out_dir) {
                    return Err(format!(
                        "--out-dir {} names a descriptor; with --remote-proxy it must be a \
                         directory path",
                        out_dir.display()
                    )
                    .into());
                }
                let exit_code = run_remote_relay_launch(
                    RemoteRelayCliArgs {
                        remote_proxy,
                        notification_socket: notification_socket.clone(),
                        notification_sink: notification_sink.clone(),
                        ca: remote_proxy_ca,
                        ca_sha256: remote_proxy_ca_sha256,
                        credential_fifo: remote_proxy_credential_fifo,
                        capture_session_request: remote_proxy_capture_session_request,
                        dial: remote_proxy_dial,
                        session_hosts: remote_proxy_session_hosts,
                        credential_shim: CredentialShimCliArgs {
                            root: remote_proxy_credential_shim_root,
                            layout: remote_proxy_credential_shim_layout,
                            agent: remote_proxy_credential_shim_agent,
                            version: remote_proxy_credential_shim_version,
                        },
                    },
                    host,
                    out_dir,
                    child_env_templates,
                    llm_api_proxy::trust_env::TrustEnvFlags {
                        node_extra_ca: inject_node_extra_ca,
                        curl_ca: inject_curl_ca,
                        codex_ca: inject_codex_ca,
                        goose_ca: inject_goose_ca,
                    },
                    inherit_child_stdio,
                    strip_cmdtrace_skip_guard,
                    session_trust_class,
                    command,
                )
                .await?;
                drop(logging_guard);
                std::process::exit(exit_code);
            }
            let exit_code = run_raw_tls_mitm_launch(
                origins,
                host,
                listen_fd,
                out_dir,
                trust_dir,
                routes,
                upstream_ca_cert,
                !disable_http2,
                notification_socket,
                notification_sink,
                shim,
                node_connect_shim,
                native_hide_preload_skip_count,
                child_env_templates,
                inject_node_extra_ca,
                inject_curl_ca,
                inject_codex_ca,
                inject_goose_ca,
                inherit_child_stdio,
                strip_cmdtrace_skip_guard,
                populate_command_allowlist,
                SecretShieldingCliArgs {
                    mode: secret_shield_mode,
                    secrets: {
                        let mut secrets = shield_secret;
                        if let Some(path) = shield_secrets_file.as_deref() {
                            secrets
                                .extend(llm_api_proxy::secret_shielding::take_secrets_file(path)?);
                        }
                        secrets
                    },
                    from: shield_from,
                    env: shield_env,
                    patterns: shield_patterns,
                    department_patterns: shield_department_patterns,
                    trust_class: session_trust_class,
                },
                agent,
                agent_version,
                request_log,
                DataHandlingCliArgs {
                    plaintext_artifacts,
                    request_fixtures,
                    capture_dir_max_bytes,
                    credential_broker,
                    credential_broker_dir,
                },
                llm_api_proxy::mitm::CaptureAttribution {
                    ah_session_id: ah_session_id.filter(|v| !v.trim().is_empty()),
                    task_id: ah_task_id.filter(|v| !v.trim().is_empty()),
                    credential_account: credential_account.filter(|v| !v.trim().is_empty()),
                },
                AccountCacheCliArgs {
                    account_credentials,
                    active_account,
                    active_account_file,
                    cache_affinity_ledger,
                    account_limits_database,
                    account_limits_device_id,
                    account_limits_agent,
                    account_limits_ingest,
                    account_health_dir,
                    account_health_agent,
                    organization_refusal_marker,
                },
                monitor_bootstrap,
                agent_overload_timing,
                manager_feed,
                prefix_normalization,
                proxy_note,
                agent_config_delivery,
                question_rewrite,
                DeviceCaCliArgs {
                    dir: device_ca_dir,
                    key_fifo: device_ca_key_fifo,
                },
                collection_mode,
                overload.policy(),
                llm_traffic,
                proxy_silence,
                command,
            )
            .await?;
            drop(logging_guard);
            std::process::exit(exit_code);
        }
        Commands::ColdCacheLedger {
            action: ColdCacheLedgerAction::Report { state_dir, json },
        } => {
            run_cold_cache_ledger_report(&state_dir, json)?;
        }
        Commands::AccountCacheSimulator {
            config,
            listen,
            ready_file,
        } => {
            let config =
                llm_api_proxy::account_cache_simulator::SimulatorConfig::from_json_file(&config)?;
            let simulator = llm_api_proxy::account_cache_simulator::spawn(config, listen).await?;
            if let Some(path) = ready_file {
                std::fs::write(&path, simulator.base_url())?;
            }
            tracing::info!(addr = %simulator.addr(), "account cache simulator serving");
            simulator.wait().await?;
        }
        #[cfg(unix)]
        Commands::CredentialBrokerServe {
            dir,
            listen,
            secret_file,
            upstream_ca_cert,
            upstream_proxy,
        } => {
            run_credential_broker_serve(dir, listen, secret_file, upstream_ca_cert, upstream_proxy)
                .await?;
        }
        Commands::TestServer {
            port,
            host,
            scenario_file,
            agent_type,
            agent_version,
            strict_tools_validation,
            backend_style,
            request_log,
            log_headers,
            log_body,
            log_responses,
            minimize_logs,
            scenario_defines,
            scenario_vars,
            catalog_models,
            antigravity_experiment_flags,
            notification_socket,
        } => {
            run_test_server(
                port,
                host,
                scenario_file,
                agent_type,
                agent_version,
                strict_tools_validation,
                backend_style,
                request_log,
                log_headers,
                log_body,
                log_responses,
                minimize_logs,
                scenario_defines,
                scenario_vars,
                catalog_models,
                antigravity_experiment_flags,
                notification_socket,
            )
            .await?;
        }
    }

    Ok(())
}

/// `serve-remote` options (the listener itself).
#[derive(clap::Args)]
struct ServeRemoteArgs {
    /// Address to bind the TLS listener to.
    #[arg(long, default_value = "127.0.0.1:18443")]
    listen: SocketAddr,

    /// CA state directory: `ca.pem` and `ca.json`, generated on the first
    /// start and reused afterwards. The CA private key is kept in the OS
    /// secret store (RLP-AREQ3): the login Keychain on macOS; the Secret
    /// Service on Linux, falling back to `ca-key.pem` (0600) with a warning
    /// on a host without one.
    #[arg(long = "state-dir", required = true)]
    state_dir: Option<PathBuf>,

    /// A DNS name or IP address the listener is reachable under. Its
    /// certificate covers these names and the CA permits them. Repeatable.
    #[arg(long = "public-name", required = true, action = clap::ArgAction::Append)]
    public_names: Vec<llm_api_proxy::remote::ca::PublicName>,

    /// Device token file: one `<sha256-hex-of-token> <device-id>` per line.
    /// Same as `--token-verifier file:<FILE>`.
    #[arg(
        long = "device-tokens",
        required_unless_present = "token_verifier",
        conflicts_with = "token_verifier"
    )]
    device_tokens: Option<PathBuf>,

    /// Where device tokens are verified: `file:<FILE>` (a static token file,
    /// as `--device-tokens`) or `server:<URL>` (introspection by the Agent
    /// Harbor server at URL, `https://`, or `http://` to a loopback host
    /// only, authenticated with the service token in
    /// `--server-service-token-file`; the CA fingerprint report is pushed to
    /// the same server at start and after every rotation).
    #[arg(long = "token-verifier", value_name = "file:FILE|server:URL")]
    token_verifier: Option<TokenVerifierSpec>,

    /// File holding the proxy's service token (`ahps_...`, minted with
    /// `ah servers proxy service-token mint`). Must be owned by this user
    /// with mode 0600 or narrower. Never pass the token itself on the
    /// command line.
    #[arg(long = "server-service-token-file", value_name = "FILE")]
    server_service_token_file: Option<PathBuf>,

    /// Extra PEM root certificate trusted for the Agent Harbor server only
    /// (a server with a self-signed certificate).
    #[arg(long = "server-ca-cert", value_name = "FILE")]
    server_ca_cert: Option<PathBuf>,

    /// Seconds a positive introspection answer is cached (0: ask the server
    /// for every connection). Negative answers are never cached.
    #[arg(
        long = "token-cache-ttl",
        value_name = "SECONDS",
        default_value_t = llm_api_proxy::remote::DEFAULT_TOKEN_CACHE_TTL.as_secs()
    )]
    token_cache_ttl: u64,

    /// Seconds between re-verifications of the tokens of open connections,
    /// so a revoked token stops inside tunnels opened before (0: never).
    #[arg(
        long = "token-revalidate-interval",
        value_name = "SECONDS",
        default_value_t = 30
    )]
    token_revalidate_interval: u64,

    /// Seconds between checks of the state directory for a rotated CA
    /// (0: only when a connection arrives).
    #[arg(
        long = "ca-watch-interval",
        value_name = "SECONDS",
        default_value_t = 5
    )]
    ca_watch_interval: u64,

    /// The URL devices reach this listener at, as reported to the server.
    /// Defaults to `https://<first --public-name>:<listen port>`.
    #[arg(long = "advertised-url", value_name = "URL")]
    advertised_url: Option<String>,

    /// Override the upstream of an intercepted provider host, in HOST=URL
    /// form (for simulated providers). Cannot add a host. For the token
    /// endpoint hosts of held logins (`auth.openai.com`, `auth.x.ai`) it
    /// redirects the proxy's own refreshes and issuer-document fetches;
    /// devices' requests there are answered by the proxy. Repeatable.
    #[arg(long = "route", value_name = "HOST=URL", action = clap::ArgAction::Append)]
    routes: Vec<llm_api_proxy::remote::RouteOverride>,

    /// Extra CA certificate PEM trusted only by the upstream client.
    #[arg(long = "upstream-ca-cert")]
    upstream_ca_cert: Option<PathBuf>,

    /// Agent Harbor configuration file whose `[credentials]` table
    /// (`storage-path`, `default-accounts`) locates this host's credential
    /// registry and names the default account per agent. Re-read for every
    /// new connection. Without it: the host's standard credentials directory
    /// and no default accounts.
    #[arg(long = "credentials-config", value_name = "FILE")]
    credentials_config: Option<PathBuf>,

    /// This host's credential registry directory (the directory holding
    /// `accounts.toml`); overrides `storage-path` of `--credentials-config`.
    #[arg(long = "credentials-dir", value_name = "DIR")]
    credentials_dir: Option<PathBuf>,

    /// Seconds a capture session may go unused before it expires.
    #[arg(
        long = "capture-session-idle-ttl",
        value_name = "SECONDS",
        default_value_t = llm_api_proxy::remote::CaptureSessionLimits::DEFAULT_IDLE_TTL.as_secs(),
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    capture_session_idle_ttl: u64,

    /// Seconds after which a capture session expires however busy it is. No
    /// limit by default: only the idle TTL and the per-device cap end a
    /// session (`specs/LLM-Request-Capture.md` § Capture-session bounds).
    #[arg(
        long = "capture-session-max-age",
        value_name = "SECONDS",
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    capture_session_max_age: Option<u64>,

    /// Most capture sessions one device holds; issuing one more evicts the
    /// device's least recently used session.
    #[arg(
        long = "capture-sessions-per-device",
        value_name = "COUNT",
        default_value_t = llm_api_proxy::remote::CaptureSessionLimits::DEFAULT_MAX_PER_DEVICE as u64,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    capture_sessions_per_device: u64,

    /// Seconds between the regular posts of the limit observations to the
    /// server (`specs/Account-Limits-Dashboard.md` AL17 sink (c), "Cadence");
    /// a limited flip, a reset change or a recorded binding goes within 2 s
    /// whatever this says. At least 1.
    #[arg(
        long = "limit-observation-flush-secs",
        value_name = "SECS",
        env = "AH_LIMIT_OBSERVATION_FLUSH_SECS",
        default_value_t = llm_api_proxy::remote::limit_outbox::DEFAULT_FLUSH_INTERVAL.as_secs(),
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    limit_observation_flush_secs: u64,

    #[command(flatten)]
    admin: AdminArgs,
}

/// Where `serve-remote` keeps its CA private key, for
/// [`llm_api_proxy::remote::CaStateDir::with_key_store`] (RLP-AREQ3): the OS
/// secret store with this binary and a sibling `ah` on the access list, and
/// whether the platform falls back to `ca-key.pem` on a host without a store
/// (Linux only).
///
/// `None` keeps the key in `ca-key.pem`. Only a test harness can ask for
/// that, and only of a debug build
/// ([`ah_proxy_ca_custody::test_harness_keeps_keys_in_files`]); a release
/// build has no way to be told to.
fn serve_remote_key_store() -> Option<(std::sync::Arc<dyn ah_proxy_ca_custody::CaKeyStore>, bool)> {
    if ah_proxy_ca_custody::test_harness_keeps_keys_in_files() {
        tracing::warn!(
            "{}=1 (debug build, test harnesses only): the CA private key is kept in ca-key.pem",
            ah_proxy_ca_custody::TEST_KEY_IN_FILE_ENV
        );
        return None;
    }
    Some((
        llm_api_proxy::device_ca::os_key_store(
            ah_proxy_ca_custody::KeystoreInteraction::of_command_line_process(),
            "ah",
            &[],
        ),
        ah_proxy_ca_custody::CustodyPlatform::current().allows_key_file_fallback(),
    ))
}

/// `cold-cache-ledger` actions.
#[derive(Subcommand)]
enum ColdCacheLedgerAction {
    /// Classify every turn of the ledger as the exporter does, and print the
    /// turns per class, the cold turns by cause and the `new_prefix` turns an
    /// earlier turn of the same session would explain. Read only; streams the
    /// file, so it may run beside the proxy.
    Report {
        /// The directory holding `cold-cache-ledger.jsonl` (for `serve-remote`,
        /// its CA state directory).
        #[arg(long = "state-dir")]
        state_dir: PathBuf,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Print the cold-cache ledger report of `state_dir` (LOSS-AREQ4).
fn run_cold_cache_ledger_report(
    state_dir: &std::path::Path,
    json: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    use llm_api_proxy::cold_cache_loss::{
        CacheLifetimeTable, REPORT_LOOKBACK_TURNS, TURN_CLASSES, report_state_dir,
    };
    let path = state_dir;
    let report = report_state_dir(state_dir, CacheLifetimeTable::default())
        .map_err(|error| format!("cold-cache ledger in {}: {error:#}", state_dir.display()))?;
    // The report is the command's output, not a log line: it is written to
    // stdout through `std::io::Write` (specs/Logging-Guidelines.md, "A failed
    // write to stdout or stderr is not a panic").
    use std::fmt::Write as _;
    let mut text = String::new();
    if json {
        text = serde_json::to_string_pretty(&report)?;
        text.push('\n');
    } else {
        let count = |counts: &std::collections::BTreeMap<&str, u64>, class: &str| {
            counts.get(class).copied().unwrap_or_default()
        };
        writeln!(text, "state directory: {}", path.display())?;
        if let Some(last) = report.checkpoint_last_seq {
            writeln!(text, "checkpoint: entries up to {last}")?;
        }
        writeln!(
            text,
            "entries on disk: {}  sessions: {}",
            report.entries, report.sessions
        )?;
        writeln!(text, "turns by class:")?;
        for class in TURN_CLASSES {
            writeln!(text, "  {class:<18} {}", count(&report.classified, class))?;
        }
        writeln!(text, "cold turns by cause:")?;
        if report.cold_by_cause.is_empty() {
            writeln!(text, "  (none)")?;
        }
        for (cause, totals) in &report.cold_by_cause {
            writeln!(
                text,
                "  {cause:<18} {} turns, {} cache-write tokens",
                totals.turns, totals.write_tokens
            )?;
        }
        writeln!(
            text,
            "new_prefix turns that extend one of the {} served turns before the immediately \
             preceding one: {} (a lower bound)",
            REPORT_LOOKBACK_TURNS - 1,
            report.new_prefix_with_an_earlier_match
        )?;
        writeln!(text, "  classified against that earlier turn instead:")?;
        for class in TURN_CLASSES {
            writeln!(
                text,
                "    {class:<16} {}",
                count(&report.new_prefix_reclassified, class)
            )?;
        }
    }
    std::io::Write::write_all(&mut std::io::stdout().lock(), text.as_bytes())?;
    Ok(())
}

/// `serve-remote` maintenance actions.
#[derive(Subcommand)]
enum ServeRemoteAction {
    /// Replace the CA in a state directory with a new key and certificate.
    /// A running `serve-remote` on that directory switches to it for new
    /// connections.
    RotateCa {
        /// CA state directory.
        #[arg(long = "state-dir")]
        state_dir: PathBuf,

        /// Public names the new CA permits (as for `serve-remote`). Repeatable.
        #[arg(long = "public-name", required = true, action = clap::ArgAction::Append)]
        public_names: Vec<llm_api_proxy::remote::ca::PublicName>,
    },
}

/// `serve-remote --token-verifier`: where device tokens are verified.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TokenVerifierSpec {
    /// A static token file.
    File(PathBuf),
    /// Introspection by the Agent Harbor server at this URL.
    Server(String),
}

impl std::str::FromStr for TokenVerifierSpec {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        if let Some(path) = input.strip_prefix("file:").filter(|path| !path.is_empty()) {
            return Ok(Self::File(PathBuf::from(path)));
        }
        if let Some(url) = input.strip_prefix("server:").filter(|url| !url.is_empty()) {
            return Ok(Self::Server(url.to_string()));
        }
        Err("expected file:<FILE> or server:<URL>".to_string())
    }
}

/// How often `serve-remote` re-reads its registry for changes of the held
/// logins it reports, when `--ca-watch-interval` is 0.
const CUSTODY_WATCH_INTERVAL: Duration = Duration::from_secs(5);

/// The local capture's context-breakdown channel (LRC-AREQ4): stops serving
/// and removes its socket file when the launch ends.
struct ContextChannelGuard {
    path: PathBuf,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ContextChannelGuard {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A duration flag where 0 means "off".
fn optional_interval(seconds: u64) -> Option<Duration> {
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

/// Run `serve-remote` until the process is stopped.
async fn run_serve_remote(args: ServeRemoteArgs) -> Result<(), Box<dyn std::error::Error>> {
    use llm_api_proxy::remote::{
        DeviceTokenVerifier, RegistrationPusher, RegistryCredentialSource, RemoteProxyConfig,
        RemoteProxyServer, ServerClient, ServerIntrospectionVerifier, ServiceToken,
        StaticTokenVerifier,
    };

    let state_dir = args.state_dir.ok_or("serve-remote requires --state-dir")?;
    // Before anything else is read: an admin file that does not load is a
    // start failure, never an open or silently disabled surface.
    let admin_auth = load_admin_auth(
        &args.admin.auth_config().unwrap_or_default(),
        args.admin.admin_listen,
    )?;
    let spec = match (args.token_verifier, args.device_tokens) {
        (Some(spec), None) => spec,
        (None, Some(file)) => TokenVerifierSpec::File(file),
        _ => {
            return Err(
                "serve-remote requires exactly one of --device-tokens and --token-verifier".into(),
            );
        }
    };
    // The server link, when tokens are verified by the server: the same
    // client introspects and pushes the CA fingerprint report.
    let mut server_client = None;
    let verifier: Arc<dyn DeviceTokenVerifier> = match spec {
        TokenVerifierSpec::File(token_file) => {
            if args.server_service_token_file.is_some() {
                return Err(
                    "--server-service-token-file needs --token-verifier server:<URL>".into(),
                );
            }
            let verifier = StaticTokenVerifier::from_file(&token_file)?;
            if verifier.is_empty() {
                tracing::warn!(
                    "device token file lists no tokens; every proxied request will be refused"
                );
            }
            Arc::new(verifier)
        }
        TokenVerifierSpec::Server(url) => {
            let token_file = args.server_service_token_file.as_deref().ok_or(
                "--token-verifier server:<URL> requires --server-service-token-file (the token \
                 is never accepted on the command line)",
            )?;
            // Display, not Debug: the error names the file and the required mode.
            let service_token =
                ServiceToken::read_file(token_file).map_err(|error| error.to_string())?;
            let client = Arc::new(ServerClient::new(
                &url,
                service_token,
                args.server_ca_cert.as_deref(),
                llm_api_proxy::remote::server_verifier::DEFAULT_SERVER_TIMEOUT,
            )?);
            tracing::info!(
                server = %url,
                token_cache_ttl_secs = args.token_cache_ttl,
                "serve-remote verifies device tokens by server introspection"
            );
            server_client = Some(client.clone());
            // The last good answers survive a restart (decision Q117).
            Arc::new(
                ServerIntrospectionVerifier::new(client, Duration::from_secs(args.token_cache_ttl))
                    .with_answers_file(
                        llm_api_proxy::remote::token_answers::AnswersFile::in_state_dir(&state_dir),
                    ),
            )
        }
    };
    // Upstream credentials come from this host's own registry (never from
    // the requests). A configuration that does not load is a start failure,
    // not a proxy that later refuses everything.
    // Held logins and agy's Google logins are refreshed by this proxy
    // against the token endpoint hosts; a `--route` for one of them (a
    // simulated provider) redirects those refreshes, and the issuer
    // documents the proxy fetches for devices
    // (`llm_api_proxy::remote::auth_host`). Nothing a device sends to those
    // hosts is forwarded.
    let routes = args.routes;
    // Every `--route` applies to the proxy's own calls for a credential too
    // (the token endpoints of the logins it refreshes, an Amp login's WorkOS
    // origin, Cursor's API host for its API-key exchange, decision Q45), not
    // only to the hosts known today to receive one: a host the proxy calls
    // itself that was left out here would get a simulated provider's test
    // credential at the real provider. Every route names an intercepted host
    // (`remote_routes` refuses others), and an override of a host the proxy
    // never calls itself has no effect on it.
    let upstream_ca_pem = match &args.upstream_ca_cert {
        Some(path) => Some(
            std::fs::read(path)
                .map_err(|error| format!("read --upstream-ca-cert {}: {error}", path.display()))?,
        ),
        None => None,
    };
    let mut refresh_endpoints =
        ah_credentials::held::RefreshEndpoints::new(upstream_ca_pem.as_deref())?;
    for route in &routes {
        refresh_endpoints =
            refresh_endpoints.with_override(&route.host, &route.upstream_base_url)?;
    }
    let credentials = RegistryCredentialSource::new(args.credentials_config, args.credentials_dir)
        .with_refresh_endpoints(refresh_endpoints);
    let credentials_config = credentials.load_config()?;
    let credentials = Arc::new(credentials);
    // Mark the store this proxy serves, so `ah credentials add` / `import` /
    // `pull` on this host take rotating logins into custody there
    // (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a login reaches the proxy host).
    llm_api_proxy::remote::mark_store(&credentials_config).await;
    tracing::info!(
        registry = %credentials_config
            .storage_dir()
            .map(|dir| dir.display().to_string())
            .unwrap_or_else(|_| "<unresolved>".to_string()),
        default_accounts = credentials_config.default_accounts.len(),
        "serve-remote injects credentials from this host's registry"
    );
    let first_public_name = args.public_names.first().cloned();
    // LRC-AREQ1: the usage feed keeps what the hub has not taken in this
    // directory while the hub is down, so a restart keeps it too.
    let usage_backlog_dir = state_dir.clone();
    // AL17 sink (c), "Kept across a restart": likewise the limit
    // observations the hub has not taken, and their next number.
    let limit_backlog_dir = state_dir.clone();
    let limit_flush_interval = Duration::from_secs(args.limit_observation_flush_secs);
    let mut limit_outbox: Option<Arc<llm_api_proxy::remote::limit_outbox::LimitObservationOutbox>> =
        None;
    let server = RemoteProxyServer::bind(RemoteProxyConfig {
        listen_addr: args.listen,
        state_dir,
        ca_key_store: serve_remote_key_store(),
        // A unit that loads the CA key credential (decision Q62) names its
        // credentials directory here; the key is read from it, never written.
        ca_key_credential: ah_proxy_ca_custody::SystemdCredential::from_env(),
        public_names: args.public_names,
        route_overrides: routes,
        upstream_ca_cert_path: args.upstream_ca_cert,
        verifier,
        credentials: credentials.clone(),
        capture_session_limits: llm_api_proxy::remote::CaptureSessionLimits {
            idle_ttl: Duration::from_secs(args.capture_session_idle_ttl),
            max_age: args.capture_session_max_age.map(Duration::from_secs),
            max_per_device: usize::try_from(args.capture_sessions_per_device).unwrap_or(usize::MAX),
        },
        ca_watch_interval: optional_interval(args.ca_watch_interval),
        token_revalidate_interval: optional_interval(args.token_revalidate_interval),
        admin: admin_auth,
        admin_listen: args.admin.admin_listen,
        limits: llm_api_proxy::remote::ListenerLimits::default(),
    })
    .await?;
    let addr = server.local_addr()?;
    if let Some(admin_addr) = server.admin_local_addr().transpose()? {
        tracing::info!(%admin_addr, "serve-remote admin surface listening");
        // Before the ready line below, which harnesses wait for.
        #[allow(clippy::disallowed_methods)]
        {
            println!("[llm-api-proxy] serve-remote admin listening on {admin_addr}");
        }
    }
    if let Some(client) = server_client {
        let advertised = match (args.advertised_url, first_public_name) {
            (Some(url), _) => url,
            (None, Some(name)) => {
                llm_api_proxy::remote::server_verifier::advertised_url(&name, addr.port())
            }
            (None, None) => return Err("serve-remote needs a --public-name".into()),
        };
        // Account Limits AL17, sink (c): the limit windows of every response
        // this proxy serves go to the same server, with the same service
        // token, which needs the `account-limits:write` scope for them.
        // Milestone EWS10: the same batches carry the latest binding per
        // account that this host records in its store (`account-bindings.json`)
        // and the server has not acknowledged.
        // LSM8-D14: through the coalescing outbox ("Delivery to the hub"),
        // which posts on its own cadence rather than on every response.
        let mut outbox_config = llm_api_proxy::remote::limit_outbox::LimitOutboxConfig {
            flush_interval: limit_flush_interval,
            state_dir: Some(limit_backlog_dir),
            ..llm_api_proxy::remote::limit_outbox::LimitOutboxConfig::new()
        };
        match credentials_config.storage_dir() {
            Ok(dir) => outbox_config.binding_store = Some(dir),
            Err(error) => tracing::warn!(
                %error,
                "serve-remote has no credentials store; its bindings are not reported"
            ),
        }
        let outbox = llm_api_proxy::remote::limit_outbox::LimitObservationOutbox::start(
            client.clone(),
            outbox_config,
        );
        limit_outbox = Some(outbox.clone());
        let reporter: Arc<dyn llm_api_proxy::account_limits::AccountLimitSink> = outbox;
        server.set_limit_reporter(reporter);
        // LOSS-AREQ1: the unspent-limits-loss counters are computed from the
        // hub's stored limit history, read with the same service token.
        server.set_limit_history_source(client.clone());
        tracing::info!("serve-remote reports the limit windows it parses to the server");
        // LRC-AREQ1: the usage record of every request it serves goes to the
        // same server, which forwards it on the session's event stream; the
        // service token needs the `llm-usage:write` scope for them.
        // What the hub does not take waits in a bounded backlog, kept in the
        // state directory during an outage (REST-Service/API.md, "The
        // proxy's backlog", "Kept across a restart").
        server.set_usage_sink(llm_api_proxy::remote::UsageForwarder::start_configured(
            client.clone(),
            llm_api_proxy::remote::UsageFeedConfig {
                state_dir: Some(usage_backlog_dir),
                ..llm_api_proxy::remote::UsageFeedConfig::new(
                    llm_api_proxy::remote::usage_feed::USAGE_QUEUE_CAPACITY,
                )
            },
        ));
        // LRC-AREQ4: the latest request bodies of each capture session stay in
        // this process's memory, and the hub's asks for a session's context
        // breakdown (which this proxy polls for: it holds no inbound channel)
        // are answered from them; the same service token (scope
        // `llm-usage:write`).
        {
            let holder = Arc::new(llm_api_proxy::context_breakdown::ContextHolder::new());
            server.set_context_holder(holder.clone());
            llm_api_proxy::context_breakdown::hub::ContextAskPoller::start(
                holder,
                client.clone(),
                server.capture_session_ended(),
            );
        }
        // M7: the operator's account switches are queued for this proxy by the
        // hub and polled for here, the same way (same service token, scope
        // `llm-usage:write`).
        server.start_switch_poller(client.clone());
        tracing::info!(%advertised, "pushing the CA fingerprint report to the Agent Harbor server");
        let tracker = Arc::new(llm_api_proxy::remote::CustodyTracker::new());
        let custody = tracker.snapshot(&credentials_config).await;
        let pusher = RegistrationPusher::start(client, advertised, custody);
        server.set_ca_change_sink(pusher.clone());
        // Push again when a held login is added or removed or its state
        // changes (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Sync of held logins). The
        // registry and its configuration are re-read on every check, as for
        // every connection.
        let interval = optional_interval(args.ca_watch_interval).unwrap_or(CUSTODY_WATCH_INTERVAL);
        let credentials = credentials.clone();
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(interval);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticks.tick().await;
                let Ok(config) = credentials.load_config() else {
                    continue;
                };
                pusher.custody_changed(tracker.snapshot(&config).await);
            }
        });
    }
    let metadata = server.ca_metadata();
    tracing::info!(
        %addr,
        ca_sha256 = %metadata.sha256,
        generated = server.generated_ca(),
        "serve-remote listening"
    );
    // serve-remote always authenticates its clients (a device token), so it
    // is never `llm_proxy_exposed`.
    llm_api_proxy::log_events::log_started(
        "serve-remote",
        &addr,
        server.admin_local_addr().is_some(),
    );
    #[allow(clippy::disallowed_methods)]
    {
        println!(
            "[llm-api-proxy] serve-remote listening on {addr} ca_sha256={}",
            metadata.sha256
        );
    }
    // A refresh journal left by a crash is recovered before the account is
    // served again; requests meanwhile wait for the recovery.
    {
        let credentials = credentials.clone();
        tokio::spawn(async move { credentials.recover_held_logins().await });
    }
    // AL17 sink (c), "Kept across a restart": on SIGTERM the limit outbox
    // flushes once, for at most 5 seconds, and keeps the rest in its file.
    tokio::select! {
        result = server.run() => result?,
        signal = terminated() => {
            signal?;
            tracing::info!("serve-remote: SIGTERM; flushing the limit observations once");
            if let Some(outbox) = &limit_outbox {
                outbox
                    .shutdown(llm_api_proxy::remote::limit_outbox::SHUTDOWN_FLUSH_BOUND)
                    .await;
            }
        }
    }
    Ok(())
}

/// Complete when the process is asked to terminate (`SIGTERM`, as systemd
/// stops a unit). On a platform without it, never.
#[cfg(unix)]
async fn terminated() -> std::io::Result<()> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    terminate.recv().await;
    Ok(())
}

/// Complete when the process is asked to terminate: never, on a platform
/// without `SIGTERM`.
#[cfg(not(unix))]
async fn terminated() -> std::io::Result<()> {
    std::future::pending().await
}

/// Run `serve-remote rotate-ca`.
fn run_rotate_ca(
    state_dir: PathBuf,
    public_names: Vec<llm_api_proxy::remote::ca::PublicName>,
) -> Result<(), Box<dyn std::error::Error>> {
    let state = match serve_remote_key_store() {
        Some((store, file_fallback)) => {
            llm_api_proxy::remote::CaStateDir::new(state_dir).with_key_store(store, file_fallback)
        }
        None => llm_api_proxy::remote::CaStateDir::new(state_dir),
    };
    let rotated = state.rotate(&public_names)?;
    let metadata = rotated.metadata();
    #[allow(clippy::disallowed_methods)]
    {
        println!(
            "[llm-api-proxy] rotated CA sha256={} rotated_at={}",
            metadata.sha256,
            metadata.rotated_at.to_rfc3339()
        );
    }
    Ok(())
}

/// Log targets that would print upstream credentials at `trace`, capped at
/// `debug` whatever `RUST_LOG` says. tungstenite's client handshake traces
/// the whole upgrade request, `Authorization` header included
/// (`tungstenite::handshake::client`, "Request: ..."), and the MITM forwards
/// WebSocket upgrades carrying the injected or rewritten account credential.
const CREDENTIAL_BEARING_LOG_TARGETS: &[&str] = &["tungstenite::handshake::client=debug"];

/// Where this process's log goes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LogDestination {
    Stdout,
    Stderr,
    /// A file: one named by `--log-file` / `--log-dir`, or, for a launch
    /// whose stdio is the agent's terminal, `AH_LOG_FILE` or the standard
    /// `llm-api-proxy` log file.
    File(PathBuf),
}

/// The component name of the log file a launch writes when its caller named
/// none (`AH_LOG_FILE`), and of the file `--log-dir` alone names.
const LOG_COMPONENT: &str = "llm-api-proxy";

impl LogDestination {
    /// The destination for `cli`, reading `AH_LOG_FILE` from the
    /// environment ([`Self::resolve`]).
    fn for_cli(cli: &Cli) -> Self {
        Self::resolve(
            &cli.command,
            &cli.logging,
            std::env::var_os(ah_logging::AH_LOG_FILE_ENV),
        )
    }

    /// Where `command` logs (`specs/LLM-Request-Capture.md` § "The wrapper's
    /// own log"), in this order:
    ///
    /// 1. `--log-file` / `--log-dir`, for every command: the file they name
    ///    (`ah_logging::CliLoggingArgs::resolve_log_path`; `--log-dir` alone
    ///    names `llm-api-proxy.log` in it). An explicit flag wins over
    ///    `AH_LOG_FILE`.
    /// 2. `AH_LOG_FILE`, only for a command `ah` starts
    ///    ([`Self::started_by_ah`]). An agent's shell inside an `ah` session
    ///    inherits `ah`'s `AH_LOG_FILE`; a `proxy` or `serve-remote` an
    ///    operator runs there by hand must not log into `ah`'s file.
    /// 3. A launch that hands its own stdio to the agent
    ///    (`raw-tls-mitm-launch --inherit-child-stdio`, local or device
    ///    relay) shares the agent's terminal, a recorded session's PTY on
    ///    which the agent's TUI is drawn, so it never logs there: without
    ///    either of the above it logs to the standard `llm-api-proxy` log
    ///    file.
    /// 4. Otherwise the operator's terminal: stdout, except the device relay
    ///    without inherited stdio, which keeps stderr.
    fn resolve(
        command: &Commands,
        logging: &ah_logging::CliLoggingArgs,
        ah_log_file: Option<std::ffi::OsString>,
    ) -> Self {
        if let Some(path) = Self::named_by_flags(logging) {
            return Self::File(path);
        }
        if let Some(path) = ah_log_file
            .filter(|path| !path.is_empty())
            .filter(|_| Self::started_by_ah(command))
        {
            return Self::File(PathBuf::from(path));
        }
        match command {
            Commands::RawTlsMitmLaunch {
                inherit_child_stdio: true,
                ..
            } => Self::File(ah_logging::get_standard_log_path_for_component(
                LOG_COMPONENT,
            )),
            // Without `--inherit-child-stdio` the agent's output goes to the
            // launch directory and the relay's stdout is its caller's; the
            // relay keeps its log on stderr as before, apart from the
            // `[llm-api-proxy]` lines it prints on stdout.
            Commands::RawTlsMitmLaunch {
                remote_proxy: Some(_),
                ..
            } => Self::Stderr,
            _ => Self::Stdout,
        }
    }

    /// The file `--log-file` / `--log-dir` name, if either is given and not
    /// empty.
    fn named_by_flags(logging: &ah_logging::CliLoggingArgs) -> Option<PathBuf> {
        let named = ah_logging::CliLoggingArgs {
            log_file: logging.log_file.clone().filter(|file| !file.is_empty()),
            log_dir: logging.log_dir.clone().filter(|dir| !dir.is_empty()),
            ..ah_logging::CliLoggingArgs::default()
        };
        // With either set, `resolve_log_path` names the file from them alone
        // and never consults `AH_LOG_FILE` (only its no-flag fallback, the
        // standard path, does).
        (named.log_file.is_some() || named.log_dir.is_some())
            .then(|| named.resolve_log_path(LOG_COMPONENT))
    }

    /// The commands `ah` starts, and so the only ones `AH_LOG_FILE` applies
    /// to. Each spawning site passes `--inherit-child-stdio`:
    ///
    /// - `raw-tls-mitm-launch --inherit-child-stdio`, the request-capture
    ///   wrapper of a local launch (`ah-cli`
    ///   `agent_launchers::wrap_command_with_transparent_request_capture_backend`);
    /// - the same, in collection mode (`ah-cli`
    ///   `agent_launchers::CollectionCapturePlan::wrapper_args`);
    /// - the same, as the device relay of a remote-proxy launch, with
    ///   `--remote-proxy` (`ah-cli` `agent::remote_llm_proxy::wrap_in_relay`).
    ///
    /// `ah agent start` sets `AH_LOG_FILE` on the wrapper to its own log file
    /// (`agent::start`, `get_current_log_file_path`).
    ///
    /// No other subcommand is started by `ah`: `test-server` is started only
    /// by test harnesses, `serve-remote`, `proxy`, `raw-tls-mitm`,
    /// `credential-broker-serve` and `account-cache-simulator` by an operator,
    /// a service manager or a script. A launch run by hand with
    /// `--inherit-child-stdio` inside an `ah` session cannot be told apart
    /// from `ah`'s and logs into `AH_LOG_FILE` too.
    fn started_by_ah(command: &Commands) -> bool {
        matches!(
            command,
            Commands::RawTlsMitmLaunch {
                inherit_child_stdio: true,
                ..
            }
        )
    }
}

/// The variable that sets the log file's filter: an `EnvFilter` directive
/// string, as `RUST_LOG` takes, in place of [`DEFAULT_LOG_FILTER`]. A
/// diagnostic knob that works in both directions: it may raise the level
/// (`trace`) or lower it (`warn`, `off`).
const PROXY_LOG_ENV: &str = "AH_LLM_API_PROXY_LOG";

/// The wrapper's own filter when `RUST_LOG` (on stdout or stderr) or
/// `AH_LLM_API_PROXY_LOG` (in a log file) names none, and `--log-level`
/// was not given.
const DEFAULT_LOG_FILTER: &str = "info,llm_api_proxy=debug";

/// The log filter for `destination`, and a note for the log when a filter it
/// was given does not parse.
///
/// An explicit `--log-level` (`level`) sets that level for every target and
/// wins over both variables (specs/Logging-Guidelines.md § Environment
/// Variable Integration: the CLI takes precedence over `RUST_LOG`). The
/// variables are inherited, and an agent's shell inside a recorded session
/// carries the recorder's `RUST_LOG=error`; a flag typed there must not be
/// silently overruled by it.
///
/// Without the flag, a variable replaces [`DEFAULT_LOG_FILTER`] when it is
/// set and parses: on stdout or stderr `RUST_LOG` (`rust_log`), in a log file
/// `AH_LLM_API_PROXY_LOG` (`proxy_log`). A log file ignores `RUST_LOG`: a
/// launch logs to a file because its stdio is the agent's terminal, and the
/// `RUST_LOG` it inherits there is the recorder's quiet default for that
/// terminal (`error`, `ah_recorder::pty::apply_recorded_child_logging_defaults`),
/// not a choice for the file. `AH_LLM_API_PROXY_LOG` applies when set and
/// not empty, whether it raises the level or lowers it; one that does not
/// parse leaves the default filter and is noted. Whatever the filter, the
/// credential-bearing targets are capped.
fn log_filter(
    destination: &LogDestination,
    level: Option<ah_logging::CliLogLevel>,
    rust_log: Option<&str>,
    proxy_log: Option<&str>,
) -> (EnvFilter, Option<String>) {
    let mut note = None;
    let chosen = match (level, destination) {
        (Some(level), _) => Some(EnvFilter::new(level.to_string())),
        (None, LogDestination::File(_)) => match proxy_log
            .filter(|directives| !directives.is_empty())
        {
            None => None,
            Some(directives) => match EnvFilter::try_new(directives) {
                Ok(filter) => Some(filter),
                Err(error) => {
                    // Scrubbed before it is quoted: the quoting escapes a
                    // newline as `\n` and a quote as `\"`, which would hide
                    // a key after it from the scrubber's word boundary, or
                    // end a token's match early.
                    let shown = ah_rest_api_contract::redaction::redact_secret_tokens(directives);
                    note = Some(format!(
                        "{PROXY_LOG_ENV}={shown:?} is not a log filter ({error}); the \
                         default filter {DEFAULT_LOG_FILTER} applies"
                    ));
                    None
                }
            },
        },
        (None, LogDestination::Stdout | LogDestination::Stderr) => {
            rust_log.and_then(|directives| EnvFilter::try_new(directives).ok())
        }
    };
    let mut env_filter = chosen.unwrap_or_else(|| EnvFilter::new(DEFAULT_LOG_FILTER));
    // The directives are constants checked by
    // `credential_bearing_log_targets_parse`; a failed parse is impossible.
    for directive in CREDENTIAL_BEARING_LOG_TARGETS {
        if let Ok(directive) = directive.parse() {
            env_filter = env_filter.add_directive(directive);
        }
    }
    (env_filter, note)
}

/// Install the log subscriber for `cli`: at [`LogDestination::for_cli`],
/// filtered by [`log_filter`], in the `--log-format` format (plaintext when
/// not given).
fn init_logging(cli: &Cli) -> Option<ah_logging::LoggingGuard> {
    init_tracing(
        LogDestination::for_cli(cli),
        cli.logging.log_level,
        cli.logging.log_format.unwrap_or(ah_logging::LogFormat::Plaintext),
    )
}

/// Install the log subscriber at `destination`. Every record passes
/// `redact_secrets` on its way out, so an upstream's error text that quotes a
/// credential is scrubbed (specs/Fleet-Observability.md FOBS-AREQ4).
///
/// A log file that cannot be opened leaves the process without a log rather
/// than falling back to a terminal the agent draws on; the reason is the one
/// line written to stderr, before the agent starts. An
/// `AH_LLM_API_PROXY_LOG` that does not parse is said the same way, in one
/// line on stderr scrubbed as the records are, as well as in a WARN record in
/// the log file. A process
/// that logs to a file also records its panics there
/// (`ah_logging::install_panic_hook`).
fn init_tracing(
    destination: LogDestination,
    level: Option<ah_logging::CliLogLevel>,
    format: ah_logging::LogFormat,
) -> Option<ah_logging::LoggingGuard> {
    let (env_filter, note) = log_filter(
        &destination,
        level,
        std::env::var("RUST_LOG").ok().as_deref(),
        std::env::var(PROXY_LOG_ENV).ok().as_deref(),
    );

    match destination {
        LogDestination::File(path) => {
            match ah_logging::init_to_file_with_filter(
                env_filter,
                format,
                &path,
                ah_logging::FileLoggingConfig::default(),
            ) {
                Ok(guard) => {
                    ah_logging::install_panic_hook();
                    if let Some(note) = note {
                        say_before_the_agent_starts(&note);
                        tracing::warn!("{note}");
                    }
                    Some(guard)
                }
                Err(error) => {
                    say_before_the_agent_starts(&format!(
                        "cannot open the log file {}: {error:#}; this launch keeps no log",
                        path.display()
                    ));
                    // Without a log, this line is the only way the operator
                    // who set the variable learns that it was not used.
                    if let Some(note) = note {
                        say_before_the_agent_starts(&note);
                    }
                    None
                }
            }
        }
        LogDestination::Stderr => {
            init_terminal_log(env_filter, format, std::io::stderr);
            None
        }
        LogDestination::Stdout => {
            init_terminal_log(env_filter, format, std::io::stdout);
            None
        }
    }
}

/// Install the log subscriber on a terminal stream, in `format`.
fn init_terminal_log<W>(env_filter: EnvFilter, format: ah_logging::LogFormat, writer: W)
where
    W: for<'writer> tracing_subscriber::fmt::MakeWriter<'writer> + Send + Sync + 'static,
{
    let builder = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_target(true)
        .with_writer(ah_logging::RedactingMakeWriter::new(writer));
    let _ = match format {
        ah_logging::LogFormat::Plaintext => builder.try_init(),
        ah_logging::LogFormat::Json => builder.json().try_init(),
    };
}

/// Say `line` on stderr, as one line of the wrapper's own, while it sets up
/// its log. The agent has not started: the terminal is still the operator's.
/// The line is scrubbed as a record is by the log's writer
/// (`redact_secret_tokens`), so a credential in it, such as one pasted into
/// `AH_LLM_API_PROXY_LOG`, is not echoed.
fn say_before_the_agent_starts(line: &str) {
    use std::io::Write as _;
    let said = ah_rest_api_contract::redaction::redact_secret_tokens(line);
    let _ = writeln!(std::io::stderr().lock(), "llm-api-proxy: {said}");
}

/// Handle exposed by [`NotificationSocketServer`] for graceful shutdown
/// from outside the task that owns `server.run()`.
struct NotificationSocketServerShutdown {
    shutdown: tokio_util::sync::CancellationToken,
    client_tracker: TaskTracker,
}

/// The **data-handling** inputs collected from the `raw-tls-mitm-launch` CLI
/// flags (TPWI **M20**).
///
/// Grouped rather than appended as three more positionals, because the three are
/// one decision: whether this session writes plaintext artifacts, and whether the
/// provider credential lives in this process or in a broker at another uid.
#[derive(Debug, Default, Clone)]
struct DataHandlingCliArgs {
    /// `--plaintext-artifacts`. An **InvokingUser**-tier request, and refused
    /// under a grant rather than ignored.
    plaintext_artifacts: bool,
    /// `--request-fixtures`: the request log keeps whole bodies (LRC-AREQ8).
    request_fixtures: bool,
    /// `--capture-dir-max-bytes`: the cap on the `plaintext/` bodies.
    capture_dir_max_bytes: Option<u64>,
    /// `--credential-broker IP:PORT`.
    credential_broker: Option<String>,
    /// `--credential-broker-dir DIR` — the form that reads the endpoint and the
    /// pid out of the broker's own handshake files.
    credential_broker_dir: Option<PathBuf>,
}

/// The RAR1 account cache-affinity inputs of `raw-tls-mitm-launch`.
#[derive(Debug, Default, Clone)]
struct AccountCacheCliArgs {
    /// `--account-credential ID=PATH`, repeatable.
    account_credentials: Vec<String>,
    /// `--active-account ID`.
    active_account: Option<String>,
    /// `--active-account-file PATH`.
    active_account_file: Option<PathBuf>,
    /// `--cache-affinity-ledger`.
    cache_affinity_ledger: bool,
    /// `--account-limits-database`.
    account_limits_database: Option<PathBuf>,
    /// `--account-limits-device-id`.
    account_limits_device_id: Option<String>,
    /// `--account-limits-agent`.
    account_limits_agent: Option<String>,
    /// `--account-limits-ingest`.
    account_limits_ingest: bool,
    /// `--account-health-dir`.
    account_health_dir: Option<PathBuf>,
    /// `--account-health-agent`.
    account_health_agent: Option<String>,
    /// `--organization-refusal-marker`.
    organization_refusal_marker: bool,
}

/// Where the ledger and its summary live under `--out-dir`.
const CACHE_AFFINITY_LEDGER_FILE: &str = "cache-affinity-ledger.jsonl";
const CACHE_AFFINITY_SUMMARY_FILE: &str = "cache-affinity-summary.json";

/// Build the MITM's account cache capture from the launcher flags.
fn build_account_cache_capture(
    args: &AccountCacheCliArgs,
    out_dir: &std::path::Path,
) -> Result<llm_api_proxy::mitm::AccountCacheCapture, Box<dyn std::error::Error>> {
    use llm_api_proxy::account_cache::{
        AccountCacheLedger, AccountCredentialProfile, AccountCredentialRewriter,
    };
    let mut profiles = Vec::new();
    for spec in &args.account_credentials {
        let (id, path) = spec.split_once('=').ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid --account-credential '{spec}', expected ID=PATH"),
            )
        })?;
        profiles.push(AccountCredentialProfile::from_json_file(
            id.trim(),
            std::path::Path::new(path.trim()),
        )?);
    }
    if profiles.is_empty() && (args.active_account.is_some() || args.active_account_file.is_some())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "--active-account / --active-account-file require at least one --account-credential",
        )
        .into());
    }
    let rewriter = if profiles.is_empty() {
        None
    } else {
        Some(std::sync::Arc::new(AccountCredentialRewriter::new(
            profiles,
            args.active_account.clone(),
            args.active_account_file.clone(),
        )?))
    };
    let ledger = if args.cache_affinity_ledger {
        Some(std::sync::Arc::new(AccountCacheLedger::create(
            &out_dir.join(CACHE_AFFINITY_LEDGER_FILE),
        )?))
    } else {
        None
    };
    let limits = build_account_limit_recorder(args)?;
    let organization_refusals = build_organization_refusal_recorder(args, out_dir)?;
    Ok(llm_api_proxy::mitm::AccountCacheCapture {
        rewriter,
        ledger,
        limits,
        organization_refusals,
    })
}

/// The MITM's recorder of organization refusals
/// (`specs/Credentials-Management.md` § Accounts their organization refuses,
/// rule 1): `--account-health-dir` names the credential store, or
/// `--organization-refusal-marker` has a sandboxed session write a marker in
/// `out_dir`; `--account-health-agent` (else `--account-limits-agent`) names
/// the agent whose accounts they record.
fn build_organization_refusal_recorder(
    args: &AccountCacheCliArgs,
    out_dir: &std::path::Path,
) -> Result<
    Option<std::sync::Arc<llm_api_proxy::launch_health::OrganizationRefusalRecorder>>,
    Box<dyn std::error::Error>,
> {
    use llm_api_proxy::launch_health::{OrganizationRefusalRecorder, RefusalTarget};
    let target = match (&args.account_health_dir, args.organization_refusal_marker) {
        (Some(dir), _) => RefusalTarget::Store(dir.clone()),
        (None, true) => RefusalTarget::Marker(out_dir.to_path_buf()),
        (None, false) => return Ok(None),
    };
    let invalid = |message: String| -> Box<dyn std::error::Error> {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, message).into()
    };
    let agent = args
        .account_health_agent
        .as_deref()
        .or(args.account_limits_agent.as_deref())
        .ok_or_else(|| {
            invalid(
                "--account-health-dir and --organization-refusal-marker need \
                 --account-health-agent (or --account-limits-agent)"
                    .to_string(),
            )
        })?;
    let agent: ah_domain_types::AgentSoftware = agent
        .parse()
        .map_err(|_| invalid(format!("unknown agent '{agent}' for organization refusals")))?;
    Ok(Some(std::sync::Arc::new(OrganizationRefusalRecorder::new(
        target, agent,
    ))))
}

/// The MITM's limit-header recorder (Account Limits Dashboard AL2), writing
/// to the daemon database `--account-limits-database` names (sink (a)), or,
/// with `--account-limits-ingest`, posting to the daemon's ingest route
/// (sink (b), AL2c). The sink option, `--account-limits-device-id` and
/// `--account-limits-agent` go together; none of them records nothing.
fn build_account_limit_recorder(
    args: &AccountCacheCliArgs,
) -> Result<
    Option<std::sync::Arc<llm_api_proxy::account_limits::AccountLimitRecorder>>,
    Box<dyn std::error::Error>,
> {
    build_account_limit_recorder_with_env(args, |name| std::env::var(name).ok())
}

/// [`build_account_limit_recorder`], reading the ingest coordinates through
/// `env` (the process environment in production).
fn build_account_limit_recorder_with_env(
    args: &AccountCacheCliArgs,
    env: impl Fn(&str) -> Option<String>,
) -> Result<
    Option<std::sync::Arc<llm_api_proxy::account_limits::AccountLimitRecorder>>,
    Box<dyn std::error::Error>,
> {
    use llm_api_proxy::account_limits::{
        AccountLimitRecorder, AccountLimitSink, DaemonDatabaseSink, DaemonIngestSink,
        INGEST_BUFFER_CAPACITY, IngestBufferSink,
    };
    let invalid = |message: String| -> Box<dyn std::error::Error> {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, message).into()
    };
    let sink_named = args.account_limits_database.is_some() || args.account_limits_ingest;
    let (device_id, agent) = match (
        sink_named,
        &args.account_limits_device_id,
        &args.account_limits_agent,
    ) {
        (false, None, None) => return Ok(None),
        (true, Some(device_id), Some(agent)) => (device_id, agent),
        _ => {
            return Err(invalid(
                "--account-limits-database (or --account-limits-ingest), \
                 --account-limits-device-id and --account-limits-agent must be given together"
                    .to_string(),
            ));
        }
    };
    let agent: ah_domain_types::AgentSoftware = agent
        .parse()
        .map_err(|_| invalid(format!("unknown --account-limits-agent '{agent}'")))?;
    if device_id.trim().is_empty() {
        return Err(invalid("--account-limits-device-id is empty".to_string()));
    }
    // The ingest coordinates of a launch whose daemon answered (the session
    // listener's URL and the token), when this wrapper was given an ingest sink
    // and they are usable.
    let ingest = if args.account_limits_ingest {
        let url = env(ah_rest_api_contract::ACCOUNT_LIMITS_INGEST_URL_ENV);
        let token = env(ah_rest_api_contract::ACCOUNT_LIMITS_INGEST_TOKEN_ENV);
        match (url, token) {
            (Some(url), Some(token)) => {
                match IngestBufferSink::new(&url, token, INGEST_BUFFER_CAPACITY) {
                    Ok(sink) => Some(sink),
                    Err(error) => {
                        tracing::debug!(
                            error = %format!("{error:#}"),
                            "account limits: the ingest coordinates are unusable"
                        );
                        None
                    }
                }
            }
            _ => {
                tracing::debug!(
                    "account limits: --account-limits-ingest without the session listener's \
                     coordinates in the environment"
                );
                None
            }
        }
    } else {
        None
    };
    let sink: std::sync::Arc<dyn AccountLimitSink> = match (&args.account_limits_database, ingest) {
        // RA-M1b S3: a launch on the host whose daemon answered. The daemon
        // commits the observations; the proxy only reads the cached windows,
        // through one read-only connection.
        (Some(database), Some(ingest)) => std::sync::Arc::new(DaemonIngestSink::new(
            ingest,
            database.clone(),
            ah_local_db::DEFAULT_TENANT_ID.to_string(),
        )),
        // Sink (a): the daemon database, written directly. The launch gave no
        // ingest coordinates (no daemon answered, or an old one), or they are
        // unusable.
        (Some(database), None) => std::sync::Arc::new(DaemonDatabaseSink::new(
            database.clone(),
            ah_local_db::DEFAULT_TENANT_ID.to_string(),
        )),
        // Sink (b): a launch whose sandbox reaches no session listener hands
        // over no coordinates, and the session simply records nothing; the
        // agent's launch never fails over it.
        (None, Some(ingest)) => std::sync::Arc::new(ingest),
        (None, None) => return Ok(None),
    };
    let recorder = AccountLimitRecorder::new(sink, agent, device_id.trim().to_string());
    // AL22: a wrapper on the host (sink (a)) reports breakage over the
    // daemon's outbox route when the launcher handed it the coordinates,
    // which it does only while reporting is on. A wrapper inside a sandbox
    // (sink (b)) never reports: its only daemon credential is a session
    // capability token, which the route refuses.
    // The reporter is not even built for sink (b): it would ask the daemon
    // for the gate at once.
    let reporter = match &args.account_limits_database {
        Some(_) => breakage_reporter(&env),
        None => None,
    };
    let recorder = match reporter {
        Some(reporter) => recorder.with_breakage(reporter),
        None => recorder,
    };
    Ok(Some(std::sync::Arc::new(recorder)))
}

/// The breakage reporter of a capture wrapper on the host (milestone AL22):
/// the daemon's outbox route and the GUI token the launcher put in the
/// environment, or `None` (and a debug line) without usable coordinates.
fn breakage_reporter(
    env: &impl Fn(&str) -> Option<String>,
) -> Option<std::sync::Arc<dyn llm_api_proxy::breakage_outbox::BreakageSubmitter>> {
    use llm_api_proxy::breakage_outbox::{
        BREAKAGE_OUTBOX_TOKEN_ENV, BREAKAGE_OUTBOX_URL_ENV, BreakageOutboxCoordinates,
    };
    let (Some(base_url), Some(token)) =
        (env(BREAKAGE_OUTBOX_URL_ENV), env(BREAKAGE_OUTBOX_TOKEN_ENV))
    else {
        return None;
    };
    BreakageOutboxCoordinates { base_url, token }.reporter()
}

/// The one refusal of the provider credential broker in this release:
/// `credential-broker-serve` and a launch's `--credential-broker` /
/// `--credential-broker-dir` end here, before anything else they would do.
fn refuse_credential_broker(named: &str) -> Result<(), Box<dyn std::error::Error>> {
    Err(Box::new(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!(
            "credential_broker_refused: {named}: this release has no provider credential \
             broker."
        ),
    )))
}

/// Run the credential broker process (TPWI **M20**).
#[cfg(unix)]
async fn run_credential_broker_serve(
    dir: PathBuf,
    listen: String,
    secret_file: PathBuf,
    upstream_ca_cert: Option<PathBuf>,
    upstream_proxy: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    use llm_api_proxy::credential_broker::{
        BrokerDaemonConfig, BrokerUpstreamConfig, serve as serve_broker,
    };

    // Before the secret file is read or anything is bound.
    refuse_credential_broker("credential-broker-serve")?;

    let listen_addr: std::net::SocketAddr = listen.parse().map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid --listen {listen:?}: {e}"),
        )
    })?;
    if !listen_addr.ip().is_loopback() {
        return Err(Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "broker_endpoint_not_loopback: refusing to bind the credential broker on \
                 {listen_addr}; it is reachable from this host only"
            ),
        )));
    }

    let mut upstream = BrokerUpstreamConfig::with_ca_cert(upstream_ca_cert);
    if let Some(url) = &upstream_proxy {
        upstream.proxy_loopback_only(url)?;
    }

    serve_broker(BrokerDaemonConfig {
        dir,
        listen_addr,
        secret_file,
        upstream,
    })
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
/// Raw secret-shielding inputs collected from the `raw-tls-mitm-launch` CLI
/// flags, before they are resolved into a [`SecretShieldingConfig`].
#[derive(Debug, Default, Clone)]
struct SecretShieldingCliArgs {
    /// `off` | `on` | `strict`; `None`/unrecognized is treated as `off`.
    mode: Option<String>,
    secrets: Vec<String>,
    from: Vec<String>,
    env: Vec<String>,
    /// Enable the M3 pattern/entropy backstop for undeclared secrets.
    patterns: bool,
    /// `--shield-department-pattern` names, unresolved (Department SaaS
    /// Connectors M7f). Resolved in the registry at the top of the launch,
    /// before any side effect, so an unknown name refuses it.
    department_patterns: Vec<String>,
    /// `--session-trust-class`; `None` means `trusted-local` (the pre-M16
    /// default). An unrecognized spelling is a hard error, never a default — see
    /// [`resolve_session_trust_class`].
    trust_class: Option<String>,
}

/// Resolve `--session-trust-class` against the executor-propagated grant marker.
///
/// Thin on purpose: the decision, its truth table and its exhaustive sweep live
/// in [`ah_config_types::session_trust::resolve_session_trust_class`], so this
/// process and any other consumer cannot disagree about what a flag means. The
/// only thing added here is reading the marker from *this* process's
/// environment.
///
/// The marker is a **floor**: omitting the flag under a grant still yields
/// `third-party-no-store`, and asking for `trusted-local` under a grant is a
/// launch **refusal** rather than a silent downgrade. Without that, the flag
/// would be an argument-provenance surface — enforcement by convention, defeated
/// by any caller that passes the trusted value.
fn resolve_trust_class_from_flag_and_env(
    raw: Option<&str>,
) -> Result<SessionTrustClass, TrustClassRefusal> {
    resolve_session_trust_class(raw, third_party_grant_presence_from_env())
}

/// Build the shielding components from the launch CLI flags and the
/// already-resolved department patterns
/// ([`llm_api_proxy::shielding_launch::build_shielding_components`], which
/// documents when it returns `None`).
fn build_shielding_components(
    args: &SecretShieldingCliArgs,
    department_patterns: &[ah_active_proxy::shield::ShieldPattern],
    trust_class: &SessionTrustClass,
) -> Option<ShieldingComponents> {
    llm_api_proxy::shielding_launch::build_shielding_components(
        &llm_api_proxy::shielding_launch::ShieldingLaunch {
            mode: args.mode.clone(),
            secrets: args.secrets.clone(),
            from: args.from.clone(),
            env: args.env.clone(),
            patterns: args.patterns,
            department_patterns: department_patterns.to_vec(),
        },
        trust_class,
    )
}

/// The session's monitor bootstrap from `--monitor-bootstrap` (Agent
/// Notification Channel M9), its ledger defaulting into the capture directory
/// `out_dir`. `None` — logged — when the spec does not parse, does not
/// validate, or its ledger cannot be opened: the session then runs
/// unbootstrapped rather than failing to launch, since the monitor is a
/// notification channel and not a precondition of the agent's work.
/// The session's agent overload timing from `--agent-overload-timing`, or
/// `None`, said in the log, when it does not parse or validate: the hold then
/// keeps the configured deadline.
fn parse_agent_overload_timing(
    json: &str,
) -> Option<std::sync::Arc<ah_domain_types::overload_timing::AgentOverloadTimingSpec>> {
    let spec = match serde_json::from_str::<ah_domain_types::overload_timing::AgentOverloadTimingSpec>(
        json,
    ) {
        Ok(spec) => spec,
        Err(error) => {
            tracing::warn!(
                operation = "agent_overload_timing",
                %error,
                "ignoring an --agent-overload-timing that does not parse; the overload hold keeps \
                 the configured deadline"
            );
            return None;
        }
    };
    if let Err(reason) = spec.validate() {
        tracing::warn!(
            operation = "agent_overload_timing",
            %reason,
            "ignoring an unusable --agent-overload-timing; the overload hold keeps the configured \
             deadline"
        );
        return None;
    }
    Some(std::sync::Arc::new(spec))
}

fn build_monitor_bootstrap(
    json: &str,
    out_dir: &FsPath,
) -> Option<std::sync::Arc<llm_api_proxy::monitor_bootstrap::MonitorBootstrap>> {
    let mut spec: ah_domain_types::monitor_bootstrap::MonitorBootstrapSpec =
        match serde_json::from_str(json) {
            Ok(spec) => spec,
            Err(error) => {
                tracing::warn!(
                    component = "llm-api-proxy",
                    operation = "monitor_bootstrap",
                    "ignoring a --monitor-bootstrap spec that does not parse: {error}"
                );
                return None;
            }
        };
    if spec.ledger.is_none() {
        spec.ledger =
            Some(out_dir.join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE));
    }
    match llm_api_proxy::monitor_bootstrap::MonitorBootstrap::new(spec) {
        Ok(bootstrap) => Some(std::sync::Arc::new(bootstrap)),
        Err(error) => {
            tracing::warn!(
                component = "llm-api-proxy",
                operation = "monitor_bootstrap",
                "not bootstrapping ah agent notifications for this session: {error:#}"
            );
            None
        }
    }
}

/// The session's Manager feed stage from `--manager-feed` (`FM-AREQ36`,
/// specs/Active-Proxy.md § "Journal-feed turns"), its ledger the capture
/// directory's synthesized-turn ledger. Unlike the monitor bootstrap, an
/// error fails the launch: a baseline launched without its stage would
/// forward its journal-feed turns to the model, which the Manager forbids.
fn build_manager_feed(
    json: &str,
    out_dir: &FsPath,
) -> anyhow::Result<std::sync::Arc<llm_api_proxy::manager_feed::FeedStage>> {
    use anyhow::Context as _;
    let spec: ah_domain_types::manager_feed::ManagerFeedSpec =
        serde_json::from_str(json).context("the --manager-feed spec does not parse")?;
    let ledger = llm_api_proxy::monitor_bootstrap::SynthesizedTurnLedger::open(
        &out_dir.join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE),
    )
    .context("open the synthesized-turn ledger for --manager-feed")?;
    let stage =
        llm_api_proxy::manager_feed::FeedStage::new(spec, Some(std::sync::Arc::new(ledger)))
            .context("the --manager-feed spec is invalid")?;
    Ok(std::sync::Arc::new(stage))
}

/// The session's prefix-normalization stage from `--prefix-normalization`
/// (`FM-AREQ37`, specs/Active-Proxy.md § "Prefix normalization"), its ledger
/// the capture directory's synthesized-turn ledger. An error fails the
/// launch, as for `--manager-feed`: the Manager asked for the stage, and a
/// session run without it would pay its forks' prefixes on every event.
fn build_prefix_normalization(
    json: &str,
    out_dir: &FsPath,
) -> anyhow::Result<std::sync::Arc<llm_api_proxy::prefix_normalization::PrefixNormalizer>> {
    use anyhow::Context as _;
    let spec: ah_domain_types::prefix_normalization::PrefixNormalizationSpec =
        serde_json::from_str(json).context("the --prefix-normalization spec does not parse")?;
    let ledger = llm_api_proxy::monitor_bootstrap::SynthesizedTurnLedger::open(
        &out_dir.join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE),
    )
    .context("open the synthesized-turn ledger for --prefix-normalization")?;
    let stage = llm_api_proxy::prefix_normalization::PrefixNormalizer::new(
        spec,
        std::sync::Arc::new(ledger),
    )
    .context("the --prefix-normalization spec is invalid")?;
    Ok(std::sync::Arc::new(stage))
}

/// The session's response notes from `--proxy-note` (Agent Notification
/// Channel M5), the ledger defaulting into the capture directory `out_dir`.
/// `None` — logged — when the spec does not parse, does not validate, or its
/// ledger cannot be opened: the session then runs without notes rather than
/// failing to launch, since a notification channel is not a precondition of
/// the agent's work.
fn build_note_injector(
    json: &str,
    out_dir: &FsPath,
) -> Option<std::sync::Arc<llm_api_proxy::notification_injection::NoteInjector>> {
    let mut spec: ah_domain_types::proxy_note::ProxyNoteSpec = match serde_json::from_str(json) {
        Ok(spec) => spec,
        Err(error) => {
            tracing::warn!(
                component = "llm-api-proxy",
                operation = "proxy_note",
                "ignoring a --proxy-note spec that does not parse: {error}"
            );
            return None;
        }
    };
    if spec.ledger.is_none() {
        spec.ledger =
            Some(out_dir.join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE));
    }
    match llm_api_proxy::notification_injection::NoteInjector::new(spec) {
        Ok(injector) => Some(std::sync::Arc::new(injector)),
        Err(error) => {
            tracing::warn!(
                component = "llm-api-proxy",
                operation = "proxy_note",
                "not adding notes to this session's responses: {error:#}"
            );
            None
        }
    }
}

/// The session's Shared Agent Configuration proxy delivery from
/// `--agent-config-delivery` (`specs/Shared-Agent-Configuration/Proxy-Delivery.md`),
/// its ledger defaulting into the capture directory `out_dir`. `None` —
/// logged — when the spec does not parse, does not validate, asks for
/// nothing, or its ledger cannot be opened: the session then runs with its
/// responses unedited rather than failing to launch, and the launch report
/// it was planned with says what the edit delivers.
fn build_agent_config_delivery(
    json: &str,
    out_dir: &FsPath,
) -> Option<std::sync::Arc<llm_api_proxy::agent_config_delivery::AgentConfigDelivery>> {
    let spec: ah_domain_types::agent_config_delivery::ProxyDeliverySpec =
        match serde_json::from_str(json) {
            Ok(spec) => spec,
            Err(error) => {
                tracing::warn!(
                    component = "llm-api-proxy",
                    operation = "agent_config_delivery",
                    "ignoring an --agent-config-delivery spec that does not parse: {error}"
                );
                return None;
            }
        };
    if spec.is_empty() {
        return None;
    }
    match llm_api_proxy::agent_config_delivery::AgentConfigDelivery::new(spec, out_dir) {
        Ok(stage) => Some(std::sync::Arc::new(stage)),
        Err(error) => {
            tracing::warn!(
                component = "llm-api-proxy",
                operation = "agent_config_delivery",
                "no agent-config proxy delivery for this session: {error:#}"
            );
            None
        }
    }
}

/// The `--device-ca-*` options of `raw-tls-mitm-launch`.
struct DeviceCaCliArgs {
    dir: Option<PathBuf>,
    key_fifo: Option<PathBuf>,
}

/// The exit status of a `raw-tls-mitm-launch` refused because its device CA
/// cannot be used (`EX_CONFIG` of sysexits(3)); the child never started.
const DEVICE_CA_UNUSABLE_EXIT: i32 = 78;

/// The listener's device CA (decision Q108): `Ok(None)` without
/// `--device-ca-dir` or when the CA does not permit every routed host (a
/// per-session CA then), and the CA when it loads. With
/// `--device-ca-key-fifo` its key is the one `ah` read and handed over, and
/// a key that does not arrive or does not load refuses the launch: `ah`
/// hands one over only after loading the CA itself. Without it (an `ah` from
/// before Q108) this process reads the key from the OS store with no dialog
/// and falls back to a per-session CA, with a warning, when it cannot.
async fn load_device_ca(
    device_ca: DeviceCaCliArgs,
    route_hosts: &[String],
) -> Result<Option<llm_api_proxy::remote::ProxyCa>, String> {
    let Some(dir) = device_ca.dir else {
        return Ok(None);
    };
    let Some(fifo) = device_ca.key_fifo else {
        return Ok(llm_api_proxy::device_ca::load_for_launch(&dir, route_hosts));
    };
    #[cfg(unix)]
    {
        let handed = llm_api_proxy::device_ca::read_key_fifo(&fifo).await.map_err(|reason| {
            format!(
                "the local LLM proxy's device CA cannot be used: {reason}. Run `{}` to repair \
                 it",
                ah_proxy_ca_custody::FIX_PROXY_TRUST_COMMAND
            )
        })?;
        llm_api_proxy::device_ca::load_for_launch_with(
            &dir,
            std::sync::Arc::new(handed),
            route_hosts,
        )
    }
    #[cfg(not(unix))]
    {
        let _ = (fifo, route_hosts);
        Err("--device-ca-key-fifo is supported on Unix only".to_string())
    }
}

/// The `--remote-proxy*` options of `raw-tls-mitm-launch`.
struct RemoteRelayCliArgs {
    remote_proxy: String,
    /// `--notification-socket`: where the recorder connects for the
    /// session's traffic records (specs/LLM-Traffic-Sources.md).
    notification_socket: Option<PathBuf>,
    /// `--notification-sink`: the recorder's listener, for a sandboxed relay.
    notification_sink: Option<PathBuf>,
    ca: Option<PathBuf>,
    ca_sha256: Option<String>,
    credential_fifo: Option<PathBuf>,
    /// `--remote-proxy-capture-session-request` (LRC-AREQ5).
    capture_session_request: Option<PathBuf>,
    dial: Option<SocketAddr>,
    session_hosts: Vec<String>,
    credential_shim: CredentialShimCliArgs,
}

/// The `--remote-proxy-credential-shim-*` options.
struct CredentialShimCliArgs {
    root: Option<PathBuf>,
    layout: Option<String>,
    agent: Option<String>,
    version: Option<String>,
}

impl CredentialShimCliArgs {
    /// The shim launch they describe; `None` without a root. Every value is
    /// checked here, before the credential pipe is read.
    fn parse(
        self,
    ) -> Result<Option<llm_api_proxy::remote::shim_link::CredentialShimLaunch>, String> {
        use llm_api_proxy::remote::shim_link::{CredentialShimLaunch, parse_layout};
        let Some(root) = self.root else {
            return Ok(None);
        };
        if !root.is_absolute() {
            return Err("--remote-proxy-credential-shim-root must be an absolute path".into());
        }
        let layout = self.layout.as_deref().and_then(parse_layout).ok_or(
            "--remote-proxy-credential-shim-layout must be `home`, `goose-path-root`, \
                 `grok-home` or `claude-secure-storage`",
        )?;
        let agent = self
            .agent
            .as_deref()
            .and_then(|agent| agent.parse::<ah_domain_types::AgentSoftware>().ok())
            .ok_or("--remote-proxy-credential-shim-agent names no known agent")?;
        let version = self
            .version
            .map(|version| version.trim().to_string())
            .filter(|version| !version.is_empty() && version.len() <= 128)
            .ok_or("--remote-proxy-credential-shim-version must be 1-128 characters")?;
        Ok(Some(CredentialShimLaunch {
            agent,
            version,
            root,
            layout,
        }))
    }
}

/// `raw-tls-mitm-launch --remote-proxy ...`: the device relay
/// (`llm_api_proxy::remote::relay`, decisions Q6/Q8/Q15 of the Remote LLM
/// Proxy milestones). Every refusal happens before the relay binds or the
/// agent starts.
#[allow(clippy::too_many_arguments)]
// Off Unix and Windows the credential hand-off refuses the launch before the
// relay is built, so everything after it is unreachable there.
#[cfg_attr(not(any(unix, windows)), allow(unreachable_code, unused_variables))]
async fn run_remote_relay_launch(
    args: RemoteRelayCliArgs,
    host: String,
    out_dir: PathBuf,
    child_env_templates: Vec<String>,
    trust: llm_api_proxy::trust_env::TrustEnvFlags,
    inherit_child_stdio: bool,
    strip_cmdtrace_skip_guard: bool,
    session_trust_class: Option<String>,
    command: Vec<String>,
) -> Result<i32, Box<dyn std::error::Error>> {
    use llm_api_proxy::remote::relay;

    let invalid = |message: String| -> Box<dyn std::error::Error> {
        Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            message,
        ))
    };
    // The trust-class floor is resolved first here too, so a refused class
    // (a relaxation under a third-party grant) stops this launch the same way.
    let session_trust = resolve_trust_class_from_flag_and_env(session_trust_class.as_deref())
        .map_err(|refusal| invalid(refusal.to_string()))?;
    // No session under a third-party grant in this release
    // (`ah_config_types::third_party_launch`).
    ah_config_types::third_party_launch::admit_trust_class(&session_trust)
        .map_err(|refused| invalid(refused.to_string()))?;
    let remote = ah_config_types::llm_proxy::LlmProxyUrl::parse(&args.remote_proxy)
        .map_err(|error| invalid(format!("--remote-proxy: {error}")))?;
    let ca_path = args.ca.ok_or_else(|| invalid("--remote-proxy-ca is required".into()))?;
    let ca_sha256 = args
        .ca_sha256
        .ok_or_else(|| invalid("--remote-proxy-ca-sha256 is required".into()))?;
    let listen: IpAddr = host
        .parse()
        .map_err(|error| invalid(format!("invalid host '{host}': {error}")))?;
    if !listen.is_loopback() {
        return Err(invalid(format!(
            "the device relay binds loopback only, not {listen}"
        )));
    }
    if command.is_empty() {
        return Err(invalid("child command is required".into()));
    }
    if let Some(unknown) = args.session_hosts.iter().find(|host| {
        !ah_domain_types::REMOTE_PROXY_SESSION_SCOPED_HOSTS
            .iter()
            .any(|scoped| scoped.eq_ignore_ascii_case(host.trim()))
    }) {
        return Err(invalid(format!(
            "--remote-proxy-session-host {unknown:?} is not a session-scoped host (one of {})",
            ah_domain_types::REMOTE_PROXY_SESSION_SCOPED_HOSTS.join(", ")
        )));
    }
    let credential_shim = args.credential_shim.parse().map_err(invalid)?;
    // Validate the templates before reading the credential, so a typo fails
    // without consuming the pipe.
    let placeholder: SocketAddr = SocketAddr::new(listen, 0);
    expand_child_env_templates(&child_env_templates, placeholder)?;
    // LRC-AREQ5: read before the credential too, so a bad file fails the
    // launch without consuming the pipe.
    let capture_session_replay = args
        .capture_session_request
        .as_deref()
        .map(relay::read_capture_session_replay)
        .transpose()?;

    #[cfg(unix)]
    let credential = relay::read_credential_fifo(
        &args
            .credential_fifo
            .ok_or_else(|| invalid("--remote-proxy-credential-fifo is required".into()))?,
    )
    .await?;
    // Windows (decision Q97): the "FIFO" is the name of the named pipe `ah`
    // serves the credential on, `\\.\pipe\agent-harbor-relay-credential-…`.
    #[cfg(windows)]
    let credential = relay::read_credential_pipe(
        args.credential_fifo
            .as_deref()
            .and_then(std::path::Path::to_str)
            .ok_or_else(|| invalid("--remote-proxy-credential-fifo is required".into()))?,
    )
    .await?;
    #[cfg(not(any(unix, windows)))]
    let credential: relay::RelayCredential = {
        let _ = args.credential_fifo;
        return Err(Box::new(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "remote_relay_unsupported_on_platform: the device relay takes its credential on a \
             named pipe, which this build supports on Unix and Windows only",
        )));
    };
    let credential = match capture_session_replay {
        Some(replay) => credential.with_capture_session_replay(replay),
        None => credential,
    };

    let exit_code = relay::run_launch(relay::RelayLaunch {
        remote,
        ca_path,
        ca_sha256,
        credential,
        dial: args.dial,
        out_dir,
        listen,
        trust,
        child_env: Box::new(move |relay_addr| {
            expand_child_env_templates(&child_env_templates, relay_addr)
        }),
        inherit_child_stdio,
        strip_cmdtrace_skip_guard,
        session_hosts: args.session_hosts,
        credential_shim,
        notification_socket: args.notification_socket,
        notification_sink: args.notification_sink,
        command,
    })
    .await?;
    Ok(exit_code)
}

/// How long a launch keeps trying to reach the recorder's notification sink.
/// The recorder binds it before it starts the command, so the first attempt
/// normally succeeds; the budget only covers a recorder still starting up.
const NOTIFICATION_SINK_CONNECT_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

#[allow(clippy::too_many_arguments)]
async fn run_raw_tls_mitm_launch(
    origins: Vec<SocketAddr>,
    host: String,
    listen_fd: Option<i32>,
    out_dir: PathBuf,
    trust_dir: Option<PathBuf>,
    route_args: Vec<String>,
    upstream_ca_cert: Option<PathBuf>,
    enable_http2: bool,
    notification_socket: Option<PathBuf>,
    notification_sink: Option<PathBuf>,
    shim: Option<PathBuf>,
    node_connect_shim: Option<PathBuf>,
    native_hide_preload_skip_count_override: Option<usize>,
    child_env_templates: Vec<String>,
    inject_node_extra_ca: bool,
    inject_curl_ca: bool,
    inject_codex_ca: bool,
    inject_goose_ca: bool,
    inherit_child_stdio: bool,
    strip_cmdtrace_skip_guard: bool,
    populate_command_allowlist: bool,
    secret_shielding: SecretShieldingCliArgs,
    record_agent: Option<String>,
    record_agent_version: Option<String>,
    request_log: Option<PathBuf>,
    data_handling: DataHandlingCliArgs,
    capture_attribution: llm_api_proxy::mitm::CaptureAttribution,
    account_cache_args: AccountCacheCliArgs,
    monitor_bootstrap_json: Option<String>,
    agent_overload_timing_json: Option<String>,
    manager_feed_json: Option<String>,
    prefix_normalization_json: Option<String>,
    proxy_note_json: Option<String>,
    agent_config_delivery_json: Option<String>,
    question_rewrite: QuestionRewriteCliArgs,
    device_ca: DeviceCaCliArgs,
    collection_mode: Option<String>,
    overload_policy: llm_api_proxy::overload::OverloadPolicy,
    llm_traffic: LlmTrafficArgs,
    proxy_silence: ProxySilenceArgs,
    command: Vec<String>,
) -> Result<i32, Box<dyn std::error::Error>> {
    // MACSB-AREQ2: adopt the listener `ah` bound outside the macOS sandbox
    // first, so that nothing this launch opens can be confused with it and
    // the agent this launch starts never inherits it.
    let inherited_listener = listen_fd.map(inherited_loopback_listener).transpose()?;
    // An out-dir given as an inherited directory descriptor is the wrapper's
    // alone: close-on-exec before anything is spawned, and refused while this
    // process is dumpable (`llm_api_proxy::trust_dir`). Only the descriptor's
    // flag changes here, so nothing above the trust-class check below has to
    // be undone.
    llm_api_proxy::trust_dir::withhold_inherited_out_dir(&out_dir, trust_dir.as_deref())?;

    // ---- THE SESSION TRUST CLASS IS RESOLVED FIRST, BEFORE ANY SIDE EFFECT ----
    //
    // TPWI M16 deliverable 2. This used to sit ~150 lines lower, just before the
    // shielding components were built — which was correct in outcome and wrong in
    // POSITION. By that point the launch had already generated a CA and **written
    // its private key to `out_dir`**, spawned the capture-log task, and bound the
    // notification socket. So a third-party session that asked for `trusted-local`
    // was refused *after* leaving a CA private key on disk.
    //
    // The census found this by asking where the EFFECTS are rather than by reading
    // the check (row LP04, and the standard's own "start by locating the effect").
    // A refusal that fires after the side effects is a weaker refusal than one that
    // fires before them, and this is the first statement in the function precisely
    // so there is nothing above it to undo.
    //
    // The two errors it can return are both security decisions, not typos:
    // `Unknown` (a spelling this build does not know) and `RelaxationUnderGrant`
    // (a launcher asking for the trusted class while `AH_THIRD_PARTY_GRANT` marks
    // the session as running under a grant). Defaulting either to `trusted-local`
    // would turn the floor's refusal into the floor's bypass, which is why this is
    // a `?` and not an `unwrap_or_else`.
    let session_trust = resolve_trust_class_from_flag_and_env(
        secret_shielding.trust_class.as_deref(),
    )
    .map_err(|e| -> Box<dyn std::error::Error> {
        Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            e.to_string(),
        ))
    })?;
    // This release starts no session under a third-party grant
    // (`ah_config_types::third_party_launch`): a third-party class, from the
    // flag or the grant marker, ends the launch here, before any effect.
    ah_config_types::third_party_launch::admit_trust_class(&session_trust).map_err(
        |refused| -> Box<dyn std::error::Error> {
            Box::new(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                refused.to_string(),
            ))
        },
    )?;
    // No launch is handed to a provider credential broker in this release, in
    // any trust class: a broker flag ends the launch here, before any effect.
    let broker_flags: Vec<&str> = [
        data_handling.credential_broker.as_ref().map(|_| "--credential-broker"),
        data_handling.credential_broker_dir.as_ref().map(|_| "--credential-broker-dir"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !broker_flags.is_empty() {
        refuse_credential_broker(&broker_flags.join(" and "))?;
    }
    // Department SaaS Connectors M7f: the connectors' department patterns are
    // resolved in the registry here, beside the trust class and before any side
    // effect, so an unknown name refuses the launch instead of running a
    // session in which that pattern silently does not apply.
    let department_patterns = ah_active_proxy::shield::resolve_patterns(
        &secret_shielding.department_patterns,
    )
    .map_err(|e| -> Box<dyn std::error::Error> {
        Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            e.to_string(),
        ))
    })?;
    // Collection mode (AL19) is decided before any side effect too: an agent
    // with no allow-list is refused rather than launched with forwarding, and
    // so is a host that cannot confine the agent's egress to the listener
    // (`collection_mode::confine_agent_egress`).
    let collection_guard = collection_mode
        .as_deref()
        .map(|agent| {
            llm_api_proxy::collection_mode::require_egress_confinement()?;
            llm_api_proxy::collection_mode::CollectionGuard::new(
                agent,
                Some(out_dir.join(llm_api_proxy::collection_mode::COLLECTION_REFUSED_FILE)),
            )
            .map(std::sync::Arc::new)
        })
        .transpose()
        .map_err(|e| -> Box<dyn std::error::Error> {
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                e.to_string(),
            ))
        })?;

    let collection_confined = collection_guard.is_some();

    // ---- THE PLAINTEXT-ARTIFACT WRITER, SECOND, AND BEFORE ANY SIDE EFFECT ----
    //
    // TPWI **M20** deliverable 2. This line used to be
    // `plaintext_dir: Some(out_dir.join("plaintext"))`, 140 lines lower, with no
    // reference to `session_trust` at all — so the writer the grant floor pins off was
    // enabled **unconditionally**, and `monitoring.plaintext-artifacts`'s own
    // `AbsentFloor::SafeValueIsTheDefault` ("the plaintext writer is off by default")
    // was a claim no production code backed.
    //
    // `PlaintextArtifactDir::resolve` is a config-validation step and it is placed here,
    // above the CA generation, for the same reason the trust-class resolution is first:
    // the refusal exists to prevent an artefact, and a refusal after the artefact is
    // not a refusal. It creates nothing itself — `PlaintextRecorder::new` is what calls
    // `create_dir_all`, and it is downstream of the value this returns.
    //
    // # It is also placed BEFORE the isolation gate, and that is a precedence claim
    //
    // A granted session that asks for the plaintext writer **and** has no broker fails
    // both this check and the one below. Which refusal an operator sees is decided by
    // this ordering, and the deliverable settles it: the plaintext writer is *"rejected
    // at **config-validation time**"*, so a configuration mistake outranks a statement
    // about this host's process layout. Nothing between the two has a side effect, so
    // the ordering is observable only through which refusal wins — which is exactly the
    // shape the standard says to state as a precedence claim and pin with an input
    // failing both plus a control failing only the other one.
    // `t_smoke_capture_preset_refused_under_grant` is that pair.
    let plaintext_artifacts = ah_config_types::monitoring::PlaintextArtifactDir::resolve(
        &session_trust,
        &ah_config_types::monitoring::MonitoringConfig {
            profile: None,
            // The flag is an InvokingUser-tier request. Under a grant it is REFUSED
            // rather than ignored, which is the floor's "refuses rather than
            // downgrades" requirement applied at the one call site that used to
            // ignore the question entirely.
            plaintext_artifacts: Some(data_handling.plaintext_artifacts),
            record_llm_bodies: None,
            ..Default::default()
        },
        out_dir.join("plaintext"),
        Some("--plaintext-artifacts"),
    )
    .map_err(|refusal| -> Box<dyn std::error::Error> {
        Box::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            refusal.to_string(),
        ))
    })?;
    // LRC-AREQ8: the bodies the writer keeps are capped per session, and an
    // exchange's are removed once its events went to the connected recorder,
    // except in a session that asked for request fixtures.
    let plaintext_artifacts = plaintext_artifacts.map(|dir| {
        llm_api_proxy::capture_dir::launch_plaintext_artifacts(
            dir,
            data_handling
                .capture_dir_max_bytes
                .unwrap_or(ah_domain_types::capture_dir::DEFAULT_CAPTURE_MAX_BYTES),
            data_handling.request_fixtures,
        )
    });

    // ---- RAW REQUEST-BODY CAPTURE, ALSO AT CONFIG-VALIDATION TIME ----
    //
    // TPWI **M20** deliverable 1's `ahr_raw_body_capture` clause, which is
    // `monitoring.record-llm-bodies` in this codebase. `<out-dir>/requests.jsonl`
    // carries `CapturedRequest::full_body` — the COMPLETE request payload — so it
    // is the other raw-body sink besides `plaintext/`, and it had no trust-class
    // gate at all: `--agent` alone enabled it, in any session.
    //
    // Resolved here, beside the plaintext decision and above every side effect, for
    // the same reason: both are configuration refusals and a refusal after the
    // artefact is not a refusal. `record_agent.is_some()` is the OPT-IN; the trust
    // class is the GRANT BINDING; and the two are separate inputs so neither
    // conjunct can stand in for the other.
    let raw_body_sink = ah_config_types::monitoring::RawBodyCaptureSink::resolve(
        &session_trust,
        &ah_config_types::monitoring::MonitoringConfig {
            profile: None,
            plaintext_artifacts: None,
            record_llm_bodies: None,
            ..Default::default()
        },
        // LRC-AREQ8: whole bodies only when fixtures are asked for.
        record_agent.is_some() && data_handling.request_fixtures,
        request_log.clone().unwrap_or_else(|| out_dir.join("requests.jsonl")),
        Some("--request-fixtures"),
    )
    .map_err(|refusal| -> Box<dyn std::error::Error> {
        Box::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            refusal.to_string(),
        ))
    })?;

    // ---- THE AHR TRAFFIC CAPTURE, ALSO AT CONFIG-VALIDATION TIME ----
    //
    // HD-AREQ5 (`specs/Halt-Discovery.md` § "LLM traffic capture in AHR"): the
    // session's full LLM traffic, redacted, for its AHR file. It is the same
    // complete payloads as the raw-body sink above, so it is refused under a
    // grant by the same rule with the same id, here, before any side effect.
    let llm_traffic_capture = llm_traffic.resolve(&session_trust)?;
    if llm_traffic_capture.is_some() && notification_socket.is_none() {
        tracing::warn!(
            "--record-llm-traffic-in-ahr without --notification-socket: there is no recorder \
             to hand the traffic to, so none is captured"
        );
    }
    let llm_traffic_session_id = capture_attribution.ah_session_id.clone().unwrap_or_default();

    // ---- SESSION SILENCE DETECTION, ALSO AT CONFIG-VALIDATION TIME ----
    //
    // HD-AREQ2 (`specs/Halt-Discovery.md` § "Session silence detection"),
    // on by default since HD-AREQ8 and switched independently of the capture
    // above (the launcher passes the flag when it is on): it stores no payload, so no
    // trust class refuses it, but an unusable threshold is an error here
    // rather than a session that is silently unwatched.
    let proxy_silence_policy = proxy_silence.policy()?;
    // A sink is a recorder too: a launch inside the macOS sandbox binds no
    // socket and delivers to the recorder's sink, and the detector is
    // installed on that path (`NotificationSocketServer::sink_only`). Since
    // HD-AREQ8 every such launch passes the flag, so a warning keyed on the
    // socket alone would say "not watched" of every one of them, falsely.
    if proxy_silence_policy.is_some()
        && notification_socket.is_none()
        && notification_sink.is_none()
    {
        tracing::warn!(
            "--proxy-silence-threshold without --notification-socket or --notification-sink: \
             there is no recorder to raise a silence incident with, so the session is not watched"
        );
    }

    // ---- ACCOUNT CREDENTIAL PROFILES, ALSO AT CONFIG-VALIDATION TIME ----
    //
    // RAR1. `--account-credential` loads provider credential material into THIS
    // process, which runs beside the agent. Under a third-party grant the
    // credential belongs in the broker at another uid, so the profiles are
    // refused here, above every side effect, exactly like the plaintext writer.
    if session_trust.third_party_no_store().is_some()
        && !account_cache_args.account_credentials.is_empty()
    {
        return Err(Box::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "account_credential_rewrite_forbidden: --account-credential loads provider \
             credentials into the agent-colocated proxy, which a third-party-no-store \
             session must not do; use the credential broker",
        )));
    }

    // ---- THE ISOLATION GATE, THIRD, AND STILL BEFORE ANY SIDE EFFECT ----
    //
    // TPWI **M18** built this as an unconditional refusal, because this launcher
    // spawns the MITM proxy and the agent child in **one process tree under one UID**:
    // a prompt-injected agent can `ptrace` its parent, read
    // `/proc/$PPID/{environ,mem,maps}`, open any socket the parent bound, and trigger a
    // core dump. "The agent process cannot read the credential" is a claim about the
    // operating system, and at one UID the OS does not enforce it.
    //
    // TPWI **M20** (M19 residual 1 / M18 residual 1) is where the *working* path lands.
    // The refusal above was fail-closed and correct, and it was also the whole of the
    // crate's production use — so for a third-party grant there was no brokered path at
    // all, which is not the product. With `--credential-broker-dir` the launcher now has
    // a second uid to put in the profile: the broker's, read from the **broker's own**
    // `/proc/<pid>/status`. If the two uids differ (and the rest of the profile holds)
    // `establish` yields the witness and the launch PROCEEDS, with the provider
    // credential living in the broker process and injected at egress there.
    //
    // Three properties of the shape, each of which closes a way this could have been
    // decorative:
    //
    // - **With no broker flag the refusal is exactly M18's.** Nothing about the
    //   fail-closed default changed; the brokered path is additive.
    // - **The broker's uid is an observation, not an argument.** There is deliberately
    //   no `--broker-uid`: `broker_pid_and_real_uid` reads the pid the broker published
    //   and then asks the kernel what that pid runs as. A launcher that trusted its own
    //   flag would be restating its intent, which is the shape M18's verification
    //   rejected.
    // - **The witness's REFUSAL is load-bearing**, and the mechanism is worth naming
    //   precisely because this comment used to overstate it. It said the witness "is
    //   what the brokered relay is built from below", which is not true: in
    //   `resolve_credential_broker` the witness is bound to `_witness` and the relay is
    //   built from `endpoint.into_mitm_relay()`. What makes a non-establishing launch
    //   unable to reach the relay is the `?` on `profile.establish()` — the refusal
    //   propagates out of the function before the `Ok(Some(relay))` line. That is a
    //   control-flow property, not a type-level one, and census row `B07` is the row
    //   that probes it (replacing the binding with `let _ = profile.establish();`, which
    //   compiles clean and passes `dead_code`). Corrected by M20's independent
    //   verification; the distinction matters because "the type threads the proof" and
    //   "the error propagates" fail differently under a later edit.
    //
    // Unix-only because the *mechanism* is: `ah-credential-broker`'s isolation module is
    // `getuid`/`prctl`/`ptrace`, and there is no Windows equivalent that this milestone
    // landed. The non-unix branch below therefore refuses **unconditionally** rather than
    // compiling the check away — a platform whose isolation mechanism is absent must not
    // be the platform on which the gate silently disappears. (The ledger is explicit that
    // Windows job objects are a resource-control mechanism and MUST NOT be presented as
    // the isolation boundary; the real answer there is a VM or container, which is M19's.)
    //
    // THIS IS THE PRODUCTION CALLER of
    // `llm_api_proxy::credential_broker::resolve_credential_broker`. The decision
    // lives in the library so it is testable at two real uids; the call is here so
    // the gate is on the launch path rather than being a correct mechanism nobody
    // invokes — which has been this campaign's finding in M18, M19 and inside M19's
    // own census.
    #[cfg(unix)]
    let credential_broker = llm_api_proxy::credential_broker::resolve_credential_broker(
        &session_trust,
        data_handling.credential_broker.as_deref(),
        data_handling.credential_broker_dir.as_deref(),
        &out_dir,
    )
    .map_err(|refusal| -> Box<dyn std::error::Error> {
        Box::new(std::io::Error::new(
            refusal.io_error_kind(),
            refusal.to_string(),
        ))
    })?;
    #[cfg(not(unix))]
    let credential_broker: Option<llm_api_proxy::mitm::CredentialBrokerRelay> = None;
    // The broker flags are READ here and REFUSED, not ignored. On unix a broker flag
    // in a trusted-local session moves the provider credential out of this process
    // (`resolve_credential_broker`'s second row). This build has no broker, so a
    // launcher that ignored the flag would keep the credential in-process while the
    // operator believed it was brokered: a silent downgrade of an explicit request.
    // In this release `refuse_credential_broker` above refuses every broker flag
    // first, so this check is a second line behind it.
    #[cfg(not(unix))]
    {
        let named: Vec<&str> = [
            data_handling.credential_broker.as_ref().map(|_| "--credential-broker"),
            data_handling.credential_broker_dir.as_ref().map(|_| "--credential-broker-dir"),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !named.is_empty() {
            return Err(Box::new(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                format!(
                    "credential_broker_unsupported_on_platform: {} names a credential broker, \
                     and this platform has none. The broker's isolation mechanism is unix-only, \
                     so `credential-broker-serve` does not exist in this build. Refusing rather \
                     than running with the provider credential in this process. Drop the flag \
                     to run a trusted-local session unbrokered, or use a VM or container \
                     executor.",
                    named.join(" and ")
                ),
            )));
        }
    }
    #[cfg(not(unix))]
    if session_trust.third_party_no_store().is_some() {
        return Err(Box::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "broker_colocated_with_agent: `raw-tls-mitm-launch` runs the proxy and the \
             agent in one process under one security context, and this platform has no \
             credential-isolation mechanism this build can check. Refusing to serve a \
             third-party BYOS grant. Windows job objects are a resource-control \
             mechanism, not an isolation boundary; use a VM or container executor.",
        )));
    }

    if command.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "child command is required",
        )
        .into());
    }
    if origins.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "at least one --origin is required",
        )
        .into());
    }

    let bind_host: IpAddr = host.parse::<IpAddr>().map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid host '{}': {}", host, e),
        )
    })?;
    // Node-redirector agents (gemini-cli, cursor-cli) handle connect(2)
    // redirection in JS via `ah_node_connect_redirect.cjs`. The native
    // LD_PRELOAD shim still propagates into the agent process and every
    // subprocess it spawns so AHR command-trace coverage is preserved
    // (specs/AHR-Event-Fusion.md "Monitoring Modes and
    // Capabilities" requires every subprocess to be traced).
    //
    // The hostile interaction with Node's `child_process.fork` IPC
    // channel — gemini-cli's `relaunchAppInChildProcess` dying with
    // `write EPIPE` because the shim's ctor races with the child's
    // libuv IPC handshake — is now scoped at the shim layer: the
    // Linux shim ctor reads `/proc/self/exe`, and inside Node it skips
    // the recorder-socket handshake and leaves its own state in
    // `Disabled` (trace hooks short-circuit). Auto-propagation stays
    // on so the shim continues to flow into every grandchild Node
    // spawns. See `crates/ah-command-trace-shim/src/platform/linux.rs`.
    if shim.is_some() && node_connect_shim.is_some() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "--shim and --node-connect-shim are mutually exclusive",
        )
        .into());
    }
    let routes = parse_mitm_routes(route_args)?;

    // Owner-only from the capture root down (decision Q115).
    llm_api_proxy::capture_dir::create_private_dir_all(&out_dir)?;
    // Held until this launch returns, after the agent has exited, so the
    // `/tmp` cleaner cannot delete what the session records below it while
    // the session runs, nor `ca.pem` when no trust directory is given (the
    // trust directory has a hold of its own,
    // `llm_api_proxy::capture_dir::hold_launch_dir`).
    let _launch_dir_hold = llm_api_proxy::capture_dir::hold_launch_dir_or_warn(&out_dir);
    // RAR1: profiles are validated before any CA material is written, so a bad
    // `--account-credential` refuses the launch without side effects.
    let account_cache = build_account_cache_capture(&account_cache_args, &out_dir)?;
    let account_cache_ledger = account_cache.ledger.clone();
    let account_limit_recorder = account_cache.limits.clone();
    // RLP-AREQ2/3: the listener's CA. On macOS the persistent device CA,
    // trusted at installation, when it loads and covers every routed host;
    // otherwise a per-session CA. Either way the signing key stays in this
    // process: only `ca.pem` is written, to the trust directory, for the
    // child's trust environment (`specs/Remote-LLM-Proxy-Trust.md` § CA trust
    // and key custody; `llm_api_proxy::trust_dir`).
    let route_hosts: Vec<String> = routes.keys().cloned().collect();
    let listener_ca = match load_device_ca(device_ca, &route_hosts).await {
        Ok(ca) => ca,
        Err(refusal) => {
            // Refused before the child starts (decision Q108): on stderr,
            // which `ah` and the person at the terminal see, never in the
            // agent's own output on stdout.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "llm-api-proxy: {refusal}. The launch is refused before the agent starts."
            );
            tracing::error!(%refusal, "the device CA cannot be used; the launch is refused");
            return Ok(DEVICE_CA_UNUSABLE_EXIT);
        }
    };
    let (ca_cert_pem, ca_key_pem) = match listener_ca {
        Some(device) => (
            device.cert_pem().to_string(),
            zeroize::Zeroizing::new(device.key_pem().to_string()),
        ),
        None => {
            let generated = generate_ca("agent-harbor-raw-tls-mitm-launcher-ca")?;
            (
                generated.cert_pem.clone(),
                zeroize::Zeroizing::new(generated.key_pem.clone()),
            )
        }
    };
    // The child is handed the trust directory, never the out-dir itself when a
    // trust directory is given (`llm_api_proxy::trust_dir`).
    let trust_dir = llm_api_proxy::trust_dir::prepare_trust_dir(&out_dir, trust_dir.as_deref())?;
    let ca_cert_path = llm_api_proxy::mitm::write_ca_cert_to_dir(&ca_cert_pem, trust_dir.path())?;

    let (capture_tx, capture_rx) = broadcast::channel(64);
    let capture_path = out_dir.join(llm_api_proxy::capture_dir::CAPTURE_LOG_FILE_NAME);
    let capture_task = tokio::spawn(write_capture_log(capture_rx, capture_path));
    // Track the notification socket's per-client handlers so we can drain
    // them after the MITM handlers have all flushed `event_tx.send(...)`.
    // The handlers loop on `event_rx.recv().await` and write to the unix
    // socket; without an explicit drain step they may exit (via runtime
    // drop) with the last `LlmRequest` event still queued in the broadcast
    // buffer, never written to the recorder.
    let mut notification_server_handle: Option<(
        NotificationSocketServerShutdown,
        tokio::task::JoinHandle<()>,
    )> = None;
    // The recorder's current `ah.turn`, which it reports over the
    // notification socket; the LLM spans parent under it
    // (`specs/OpenTelemetry-Observability-Export.md` § "W3C Trace Context
    // Propagation Across Process Boundaries").
    let recorder_turn = llm_api_proxy::otel::RecorderTurn::default();
    // A launch handed only `--notification-sink` binds nothing: it is the
    // capture the macOS default sandbox runs, whose `bind(2)` Seatbelt
    // refuses, and it delivers only by connecting to the recorder's sink
    // (specs/LLM-Request-Capture.md, LRC-AREQ6).
    let notification_server = match (notification_socket, notification_sink.as_deref()) {
        (Some(socket_path), _) => {
            tracing::info!(
                "Starting raw MITM launch notification socket at {:?}",
                socket_path
            );
            Some(NotificationSocketServer::bind_or_sink_only(&socket_path).await?)
        }
        (None, Some(sink)) => {
            tracing::info!(
                sink = %sink.display(),
                "Raw MITM launch binds no notification socket; delivering to the recorder's sink only"
            );
            Some(NotificationSocketServer::sink_only())
        }
        (None, None) => None,
    };
    // HD-AREQ6: the listener's held overload sequences, made before either so
    // the notification socket's provider prober reads the listener's.
    let overload_sequences = llm_api_proxy::overload_sequence::OverloadHoldSequences::default();
    let notification_event_tx = if let Some(mut server) = notification_server {
        server.set_recorder_turn(recorder_turn.clone());
        server.set_overload_prober(llm_api_proxy::overload_probe::OverloadProber::new(
            overload_sequences.clone(),
        ));
        // LLM-Traffic-Sources: this wrapper runs the agent and captures its
        // requests, so it declares the launch's sources, and only it knows
        // whether bodies are recorded. Every connection gets the declaration
        // first, however late the recorder connects (the sink below
        // included), so it precedes every request.
        server.set_greeting(
            llm_api_proxy::notification_socket::ExpectedEventRequest::TrafficSourceRecords(
                llm_api_proxy::notification_socket::local_capture_sources_declaration(
                    llm_traffic_capture.is_some(),
                ),
            ),
        );
        if let Some(sink) = notification_sink.as_deref() {
            // Before the child starts, so the recorder's one-shot sink is
            // taken by this launch and not by anything the agent runs.
            match server.attach_outbound(sink, NOTIFICATION_SINK_CONNECT_BUDGET).await {
                Ok(()) => tracing::info!(
                    sink = %sink.display(),
                    "Delivering request-capture notifications to the recorder's sink"
                ),
                // Fail open, as for a recorder that never connects: the
                // launch runs and the recorder reports the degraded capture.
                Err(error) => tracing::warn!(
                    sink = %sink.display(),
                    %error,
                    "Could not reach the recorder's notification sink; captured requests \
                     will not reach the recorder"
                ),
            }
        }
        let event_tx = server.event_sender();
        let shutdown_handle = NotificationSocketServerShutdown {
            shutdown: server.shutdown_token(),
            client_tracker: server.client_tracker(),
        };
        let join = tokio::spawn(async move {
            if let Err(e) = server.run().await {
                tracing::error!("Notification socket server error: {}", e);
            }
        });
        notification_server_handle = Some((shutdown_handle, join));
        Some(event_tx)
    } else {
        None
    };
    if let Some(tx) = notification_event_tx.as_ref() {
        let subscriber_timeout = raw_mitm_notification_subscriber_timeout();
        if wait_for_notification_subscriber(
            tx,
            subscriber_timeout,
            RAW_MITM_NOTIFICATION_SUBSCRIBER_POLL_INTERVAL,
        )
        .await
        {
            tracing::info!("Notification socket subscriber connected before child launch");
        } else {
            tracing::warn!(
                timeout_ms = subscriber_timeout.as_millis(),
                "No notification socket subscriber connected before child launch; early LLM events may be dropped"
            );
        }
    }

    // Track every per-connection MITM handler so we can drain them when the
    // child exits. Without this, the `event_tx.send(LlmRequest)` performed on
    // the response side of `handle_tls_connection` is killed mid-flight when
    // the tokio runtime is dropped, and the trailing inference event for the
    // last in-flight request never reaches the notification socket -- which
    // surfaces as `transparent_request_capture_ahr_matrix_records_llm_requests`
    // intermittently observing zero LLM events for one of the matrix cases.
    let mitm_connection_tracker = TaskTracker::new();
    // Outbound Secret Shielding (M1 request path + M2 response path + M3 backstop
    // / strict gate): when the launcher passes `--secret-shield-mode on|strict`,
    // build the request runtime and response rehydrator from one shared
    // value↔placeholder map and activate both ends of the transform. When mode
    // is `off`/unset both hooks stay `None`, so a real session activates
    // shielding end-to-end only when configured.
    //
    // `session_trust` was resolved at the very top of this function, before any
    // side effect — see the comment there for why the position matters.
    let shielding =
        build_shielding_components(&secret_shielding, &department_patterns, &session_trust);
    let (request_shield_runtime, response_rehydrator, telemetry_shield) = match shielding {
        Some(components) => (
            Some(components.request_shield_runtime),
            components.response_rehydrator,
            components.telemetry_shield,
        ),
        None => (
            None,
            None,
            llm_api_proxy::secret_shielding::telemetry_shield(None),
        ),
    };
    // OpenTelemetry: the session's LLM spans, when the launcher handed this
    // wrapper an enabled `[telemetry.otel]` table.
    let telemetry = llm_api_proxy::otel::ProxyTelemetry::install_from_env_or_log(
        telemetry_shield,
        recorder_turn,
    );
    let telemetry_for_shutdown = telemetry.clone();
    // Native SSH-Remote-Sessions routing (Proxy-Driven-Command-Routing, M20
    // steps 3-4): when the launcher requests proxy-sourced command routing
    // (`--populate-command-allowlist`, emitted by `ah agent start` for native
    // agents whose launch machinery must run local — currently gemini), stand up
    // an in-process server-owned per-command allowlist THIS proxy owns. The MITM
    // response path inserts the model's declared tool command(s) into it (the
    // happens-before handshake, before the response reaches the agent); the
    // agent's command-trace shim consumes matches from the SAME shared allowlist
    // over `AH_CMDTRACE_ALLOWLIST_SOCKET`, so its runtime relaunch + launch helpers
    // run LOCAL and only its declared tool command routes to the remote
    // command-exec service. This RETIRES route-everything for that agent. When the
    // flag is absent (the ACP chain, or a native agent still on route-everything)
    // this stays `None` and the MITM insert is a no-op — no behavior change.
    // @spec specs/Proxy-Driven-Command-Routing.md
    let allowlist_service = if populate_command_allowlist {
        match start_native_allowlist_service().await {
            Ok(service) => {
                tracing::info!(
                    socket = %service.socket_path.display(),
                    "native command-routing allowlist service bound (proxy-sourced population)"
                );
                Some(service)
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to start native allowlist service; agent falls back to route-everything"
                );
                None
            }
        }
    } else {
        None
    };
    let allowlist_handle = allowlist_service.as_ref().map(|service| service.allowlist.clone());

    // Consolidated request-recorder tee (Agent-Request-Fixtures "single
    // request-capture mechanism"): when `--agent` is supplied, the transparent
    // MITM path records each shielded inference request into the SAME
    // `RequestRecorder` the mock path uses, so it can refresh the change-point
    // corpus identically. The log defaults to `<out-dir>/requests.jsonl`. Without
    // `--agent` the tee is `None` and the transparent path records nothing.
    // TPWI **M20**: raw request-body capture is **opt-in only and grant-bound**.
    //
    // `CapturedRequest::full_body` is the COMPLETE request payload, so
    // `<out-dir>/requests.jsonl` is the other raw-body sink besides `plaintext/` —
    // and it had no trust-class gate at all. `--agent` is the opt-in;
    // `monitoring.record-llm-bodies` (pinned `false` under a grant by the policy
    // floor since M17, with no production consumer until now) is the key; and a
    // granted session that opts in is **refused** rather than silently recording.
    //
    // The sink is resolved and then CONSUMED to build the tee, so the decision
    // cannot be consulted and discarded: `record_agent.is_some()` is no longer what
    // decides, the resolved `Option<RawBodyCaptureSink>` is.
    //
    // LRC-AREQ8: without `--request-fixtures` the sink is not resolved and the
    // tee still writes each request's line, with its metadata and no body.
    let request_log_path = request_log.clone().unwrap_or_else(|| out_dir.join("requests.jsonl"));
    let request_record_tee = record_agent.as_ref().map(|agent| {
        let recorder = match raw_body_sink.as_ref() {
            Some(sink) => llm_api_proxy::request_recorder::RequestRecorder::new(Some(
                sink.path().to_string_lossy().to_string(),
            )),
            None => llm_api_proxy::request_recorder::RequestRecorder::new(Some(
                request_log_path.to_string_lossy().to_string(),
            ))
            .without_bodies(),
        };
        llm_api_proxy::request_recorder::RequestRecordTee {
            recorder,
            agent: agent.clone(),
            version: record_agent_version.clone().unwrap_or_default(),
        }
    });

    // Captured before the value moves into the config. `None` is reported as JSON
    // `null` rather than omitted: an absent key reads as "this build does not know
    // about plaintext artifacts", and the distinction a reader needs is "the writer
    // did not run".
    let plaintext_artifacts_path = plaintext_artifacts
        .as_ref()
        .map(|resolved| resolved.dir().display().to_string());

    let monitor_bootstrap = monitor_bootstrap_json
        .as_deref()
        .and_then(|json| build_monitor_bootstrap(json, &out_dir));
    let manager_feed = manager_feed_json
        .as_deref()
        .map(|json| build_manager_feed(json, &out_dir))
        .transpose()?;
    let prefix_normalization = prefix_normalization_json
        .as_deref()
        .map(|json| build_prefix_normalization(json, &out_dir))
        .transpose()?;
    let notification_injector =
        proxy_note_json.as_deref().and_then(|json| build_note_injector(json, &out_dir));
    let agent_config_delivery = agent_config_delivery_json
        .as_deref()
        .and_then(|json| build_agent_config_delivery(json, &out_dir));
    // Without a note spec this proxy injects nothing, but an earlier launch of
    // the same session may have: its notes are recorded in the session's
    // ledger, in this capture directory, and only those are folded out of a
    // replayed model turn (Agent Notification Channel M5).
    let mut _context_channel: Option<ContextChannelGuard> = None;
    let recorded_note_ledger = notification_injector
        .is_none()
        .then(|| out_dir.join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE));

    let mitm_config = TlsMitmConfig {
        // The spend gate is installed per session, not per listener (M3).
        spend_gate: None,
        listen_addr: SocketAddr::new(bind_host, 0),
        ca_cert_path: ca_cert_path.clone(),
        // Unused by `bind_with_ca`: the key is passed in memory below.
        ca_key_path: PathBuf::new(),
        routes: routes.clone(),
        upstream_ca_cert_path: upstream_ca_cert,
        enable_http2,
        capture_tx: Some(capture_tx.clone()),
        event_tx: notification_event_tx.clone(),
        request_shield_runtime,
        response_rehydrator,
        telemetry,
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: allowlist_handle,
        plaintext_artifacts,
        credential_broker,
        request_record_tee,
        capture_attribution,
        account_cache,
        monitor_bootstrap: monitor_bootstrap.clone(),
        notification_injector,
        task_tracker: Some(mitm_connection_tracker.clone()),
        collection_mode: collection_guard,
    };
    let proxy = match inherited_listener {
        Some(listener) => {
            TlsMitmProxy::with_listener_and_ca(mitm_config, listener, &ca_cert_pem, &ca_key_pem)?
        }
        None => TlsMitmProxy::bind_with_ca(mitm_config, &ca_cert_pem, &ca_key_pem).await?,
    };
    let proxy = match recorded_note_ledger {
        Some(ledger) => proxy.fold_notes_recorded_in(ledger),
        None => proxy,
    };
    let proxy = match question_rewrite.rewriter(Some(out_dir.as_path()), true)? {
        Some(rewriter) => proxy.with_question_rewriter(rewriter),
        None => proxy,
    };
    let proxy = proxy
        .with_overload_policy(overload_policy)
        .with_agent_overload_timing(
            agent_overload_timing_json.as_deref().and_then(parse_agent_overload_timing),
        )
        .with_overload_sequences(overload_sequences);
    let proxy = match manager_feed {
        Some(stage) => proxy.with_manager_feed(stage),
        None => proxy,
    };
    let proxy = match prefix_normalization {
        Some(stage) => proxy.with_prefix_normalization(stage),
        None => proxy,
    };
    let proxy = match agent_config_delivery {
        Some(stage) => proxy.with_agent_config_delivery(stage),
        None => proxy,
    };
    // LRC-AREQ4: this process holds the plaintext of a local session's requests,
    // so it keeps the latest bodies in memory and serves the owner-only channel
    // the daemon and the recorder ask for the context breakdown on, at the path
    // derived from the session id. Without a session id nothing could find it.
    let proxy = {
        let holder = std::sync::Arc::new(llm_api_proxy::context_breakdown::ContextHolder::new());
        if !llm_traffic_session_id.is_empty() {
            let path = ah_context_channel::socket_path(&llm_traffic_session_id);
            match llm_api_proxy::context_breakdown::local::serve(holder.clone(), &path) {
                Ok(task) => {
                    // The channel lives as long as this launch; its socket file
                    // goes with it.
                    _context_channel = Some(ContextChannelGuard { path, task });
                }
                Err(error) => tracing::warn!(
                    %error,
                    "cannot serve the context breakdown channel; the session's breakdown is unavailable"
                ),
            }
        }
        proxy.with_context_holder(holder)
    };
    // HD-AREQ5 and HD-AREQ2: the two per-exchange observers, each installed
    // only when its own key asked for it.
    let mut monitors = llm_api_proxy::traffic_capture::ExchangeMonitors::default();
    if let Some(policy) = &llm_traffic_capture {
        monitors = monitors.with_capture(std::sync::Arc::new(
            llm_api_proxy::traffic_capture::LlmTrafficCapture::new(
                policy,
                llm_traffic_session_id.clone(),
            ),
        ));
    }
    if let (Some(policy), Some(tx)) = (&proxy_silence_policy, &notification_event_tx) {
        // The watch task holds only a weak reference; the monitors below are
        // what keep the detector alive for the listener's lifetime.
        let detector = std::sync::Arc::new(llm_api_proxy::silence::SilenceDetector::new(
            *policy,
            llm_traffic_session_id.clone(),
            tx.clone(),
        ));
        detector.spawn_watch();
        monitors = monitors.with_silence(detector);
    }
    let proxy = match monitors.is_empty() {
        false => proxy.with_exchange_monitors(monitors),
        true => proxy,
    };
    let mitm_addr = proxy.local_addr()?;
    let proxy_task = tokio::spawn(proxy.run());

    let redirect_rule = origins
        .iter()
        .map(|origin| format!("{origin}={mitm_addr}"))
        .collect::<Vec<_>>()
        .join(",");
    let redirector = if let Some(path) = node_connect_shim {
        Redirector::Node {
            shim_path: path,
            redirect_rules: node_connect_redirect_rules(&origins, &routes, mitm_addr),
        }
    } else {
        Redirector::Native {
            shim_path: resolve_command_trace_shim(shim)?,
            redirect_rule: redirect_rule.clone(),
            redirect_hosts: route_host_redirect_rules(&origins, &routes, mitm_addr).join(","),
        }
    };
    let launcher_metadata = serde_json::json!({
        "origin": origins[0].to_string(),
        "origins": origins.iter().map(SocketAddr::to_string).collect::<Vec<_>>(),
        "mitm_listener": mitm_addr.to_string(),
        "redirect_rule": redirect_rule,
        "ca_cert": ca_cert_path,
        "http2_enabled": enable_http2,
        "redirector": redirector.metadata(),
        "inherit_child_stdio": inherit_child_stdio,
        "child_stdout": out_dir.join("child.stdout.log"),
        "child_stderr": out_dir.join("child.stderr.log"),
        "captures": out_dir.join(llm_api_proxy::capture_dir::CAPTURE_LOG_FILE_NAME),
        "plaintext": plaintext_artifacts_path,
        "credential_broker": credential_broker.map(|relay| relay.addr().to_string()),
        "cache_affinity_ledger": account_cache_ledger
            .as_ref()
            .and_then(|ledger| ledger.path().map(|path| path.display().to_string())),
    });
    std::fs::write(
        out_dir.join("launcher.json"),
        serde_json::to_vec_pretty(&launcher_metadata)?,
    )?;

    if !inherit_child_stdio {
        #[allow(clippy::disallowed_methods)]
        {
            println!("[llm-api-proxy] raw TLS MITM launcher redirect {redirect_rule}");
            println!(
                "[llm-api-proxy] raw TLS MITM launcher artifacts {}",
                out_dir.display()
            );
            match &plaintext_artifacts_path {
                Some(path) => println!("[llm-api-proxy] raw TLS MITM plaintext artifacts {path}"),
                // Said explicitly rather than left silent. The line used to print a
                // path unconditionally, which told an operator the writer was
                // running whether or not it was.
                None => println!(
                    "[llm-api-proxy] raw TLS MITM plaintext artifacts DISABLED (pass \
                     --plaintext-artifacts; refused under a third-party grant)"
                ),
            }
        }
    }

    // SBI-M4b gate: if the agent binary is LD_PRELOAD-immune (static /
    // static-pie / Go — no `PT_INTERP`, so the command-trace shim `.so` never
    // loads into it and cannot interpose its OWN `execve` of its shell tool)
    // AND remote command routing is active (`AH_REMOTE_COMMAND_EXEC_SOCKET`) AND
    // allowlist mode is on (this proxy owns/exports `AH_CMDTRACE_ALLOWLIST_SOCKET`),
    // route the agent through the `ah agent static-supervise` ptrace
    // execve-supervisor instead of launching it directly. The supervisor becomes
    // the PTY child, forks the agent as a traced child (inheriting THIS process's
    // stdio, which is already the recorder PTY — so NO `--pty-slave-fd`/setsid),
    // and rewrites the agent's tool-command `execve` into the SAME `ah agent
    // record --passthrough … -- realprog args` the shim would have produced.
    //
    // Otherwise (dynamic agent, or no remote/allowlist context) the launch is
    // UNCHANGED — dynamically-linked agents keep the byte-identical LD_PRELOAD
    // path and never enter the supervisor. @spec
    // specs/Static-Binary-Command-Interception.md (SBI-M4b)
    // Retain the ORIGINAL agent program for the LD_PRELOAD skip-count heuristic
    // below: even when we wrap the launch in `ah agent static-supervise`, that
    // count must describe the REAL agent binary, not `ah`.
    let original_agent_program = command[0].clone();
    let effective_command = maybe_wrap_static_supervise(command, allowlist_service.is_some());
    let mut child = tokio::process::Command::new(&effective_command[0]);
    let command = &effective_command;
    let stdout = if inherit_child_stdio {
        Stdio::inherit()
    } else {
        Stdio::from(std::fs::File::create(out_dir.join("child.stdout.log"))?)
    };
    let stderr = if inherit_child_stdio {
        Stdio::inherit()
    } else {
        Stdio::from(std::fs::File::create(out_dir.join("child.stderr.log"))?)
    };
    child
        .args(&command[1..])
        .stdin(Stdio::inherit())
        .stdout(stdout)
        .stderr(stderr)
        .env("AH_RAW_TLS_MITM_CA_CERT", &ca_cert_path)
        .env("AH_RAW_TLS_MITM_OUT_DIR", trust_dir.path())
        // Account Limits AL2c: the limit-ingest capability is this wrapper's
        // alone (`--account-limits-ingest`); the agent never inherits it.
        .env_remove(ah_rest_api_contract::ACCOUNT_LIMITS_INGEST_URL_ENV)
        .env_remove(ah_rest_api_contract::ACCOUNT_LIMITS_INGEST_TOKEN_ENV)
        // Account Limits AL22: so is the breakage outbox token.
        .env_remove(llm_api_proxy::breakage_outbox::BREAKAGE_OUTBOX_URL_ENV)
        .env_remove(llm_api_proxy::breakage_outbox::BREAKAGE_OUTBOX_TOKEN_ENV);
    // The telemetry vendors' credentials are this wrapper's, whose exporter has
    // read them, and the agent exports nothing: it inherits none of them
    // (specs/OpenTelemetry-Observability-Export.md § "Exporter Lifecycle").
    llm_api_proxy::otel::withhold_telemetry_credentials_from_the_agent(child.as_std_mut());
    // An Agent Harbor launcher started this process to run the agent (it
    // marked it, `ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV`): the agent
    // this starts is marked as started by this process, the agent's actual
    // parent, so a live Anti-Halting Monitor never takes it for a command.
    if std::env::var_os(ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV).is_some() {
        child.env(
            ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV,
            std::process::id().to_string(),
        );
    }
    if strip_cmdtrace_skip_guard {
        // NATIVE-TUI request capture (single wrapper hop: this proxy launches the
        // AGENT directly, NO intermediate `ah tui acp-client`). The command-trace
        // passthrough skip-guard (`AH_CMDTRACE_SKIP_REWRITE`) is set on THIS proxy
        // process so the shim does not rewrite/re-route the proxy's launch of the
        // agent — the agent must run LOCALLY here (under the MITM connect-redirect)
        // rather than being routed to the remote command-exec service (which would
        // strip the redirect env and let a Node agent's connect escape to the real
        // provider, e.g. qwen → aliyun). It must NOT be inherited by the agent:
        // the agent's OWN launched tool commands DO need to be rewritten so they
        // forward to the remote over SSH-Remote-Sessions. Strip it from the agent
        // child here — the exact analog of
        // `ah_agents::agent_init::spawn_and_initialize`'s env_remove on the ACP
        // wrapper's launch of the agent.
        //
        // NOT done for the ACP two-hop chain (proxy → acp-client → agent): there
        // the skip-guard must SURVIVE to the acp-client (so the proxy's launch of
        // the acp-client is not re-routed) and `spawn_and_initialize` strips it at
        // the final hop. So this is opt-in via `--strip-cmdtrace-skip-guard`,
        // emitted only for native (non-Acp) agents by
        // `wrap_command_with_transparent_request_capture`.
        // @spec specs/SSH-Remote-Sessions.md §4.5
        child.env_remove("AH_CMDTRACE_SKIP_REWRITE");
    }
    for assignment in expand_child_env_templates(&child_env_templates, mitm_addr)? {
        child.env(assignment.0, assignment.1);
    }
    // Export the proxy-owned allowlist socket so the agent's command-trace shim
    // runs in allowlist mode (consume-on-match) against the SAME allowlist the
    // MITM populates from the model's tool_use — retiring route-everything for the
    // native path. Present only when the native allowlist service is owned
    // (native, `--strip-cmdtrace-skip-guard`). @spec
    // specs/Proxy-Driven-Command-Routing.md
    if let Some(service) = allowlist_service.as_ref() {
        child.env("AH_CMDTRACE_ALLOWLIST_SOCKET", &service.socket_path);
    }
    // AH_CMDTRACE_SOCKET / AH_CMDTRACE_LOG are propagated from the recorder
    // through this wrapper so the agent's shim can report CommandStart/Chunk
    // events back to the AHR event fusion layer. Stripping them here was a
    // historical artifact of the "connect-redirect-only" framing that
    // predates AHR snapshot indicators.

    // Process-scoped trust in the per-session CA. The builder is shared with
    // the remote-proxy launch so both produce the same environment.
    llm_api_proxy::trust_env::TrustEnv::build(
        &ca_cert_path,
        trust_dir.path(),
        llm_api_proxy::trust_env::TrustEnvFlags {
            node_extra_ca: inject_node_extra_ca,
            curl_ca: inject_curl_ca,
            codex_ca: inject_codex_ca,
            goose_ca: inject_goose_ca,
        },
    )?
    .apply_to(&mut child);

    if matches!(redirector, Redirector::Native { .. }) {
        child.env(
            HIDE_PRELOAD_SKIP_COUNT_ENV,
            native_hide_preload_skip_count_override
                .unwrap_or_else(|| native_hide_preload_skip_count(&original_agent_program))
                .to_string(),
        );
    }
    redirector.inject(&mut child);
    // Collection mode (AL19): the agent's only TCP egress is the listener,
    // whatever proxy variables or redirector it honours.
    if collection_confined {
        llm_api_proxy::collection_mode::confine_agent_egress(&mut child, mitm_addr.port())
            .map_err(|e| -> Box<dyn std::error::Error> {
                Box::new(std::io::Error::other(e.to_string()))
            })?;
    }

    // The launcher waits for this process in the agent's place, so a stop
    // addressed to it must reach the agent, and the agent must not outlive
    // it. On Linux and macOS the agent runs as this process's stand-in:
    // termination signals are passed on, the agent dies with this process,
    // and the exit code is the agent's (`ah_proc_contain::forward_signals`).
    // The command supervisor's tree-wide stop, which the agent is sent too,
    // is not passed on: on macOS the launcher names that supervisor's record
    // of its tree-wide stops in `AH_TREE_STOP_RECORD`, which this process
    // reads and the agent, whose own launches run under no such supervisor,
    // does not inherit.
    // The agent draws on the terminal this process shares with it: while it
    // runs, nothing of this process's goes to stderr (its log is a file,
    // `LogDestination`; ah-logging's own notices and a panic's message wait).
    // When this process exits because of a stop received meanwhile, the
    // notices kept until then go to the log file instead; a stop it outlives
    // leaves them for stderr (`llm_api_proxy::terminal_reservation`).
    // The supervisor this process runs under is not the agent's: it reads
    // the record's name, the agent does not inherit it (see
    // `ah_proc_contain::tree_stops::TREE_STOP_RECORD_ENV`).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    child.env_remove(ah_proc_contain::tree_stops::TREE_STOP_RECORD_ENV);
    let stderr_reservation = inherit_child_stdio.then(ah_logging::reserve_stderr);
    spawn_test_panic_trigger();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let exit_code = {
        let mut agent = child.into_std();
        tokio::task::spawn_blocking(move || {
            llm_api_proxy::terminal_reservation::run_agent_as_stand_in(
                &mut agent,
                stderr_reservation,
            )
        })
        .await
        .map_err(std::io::Error::other)??
    };
    // Elsewhere a stop is not passed on and ends this process at once.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let exit_code = {
        #[cfg(unix)]
        let kept_notices_on_stop =
            llm_api_proxy::terminal_reservation::KeptNoticesOnStop::while_reserved(
                stderr_reservation.is_some(),
            );
        let exit_code = child.status().await?.code().unwrap_or(128);
        #[cfg(unix)]
        drop(kept_notices_on_stop);
        // The agent exited and this process outlived every stop meanwhile:
        // the terminal is the operator's again.
        drop(stderr_reservation);
        exit_code
    };
    // Graceful shutdown sequence:
    //
    // 1. Stop the accept loop so no new connection can enter the tracker.
    // 2. Drain in-flight MITM connection handlers so each one finishes
    //    parsing its response and `event_tx.send(...)`-ing the resulting
    //    `LlmRequest` into the notification socket's broadcast buffer.
    // 3. Signal the notification socket server to shut down and drain its
    //    per-client handlers; each handler keeps reading from the
    //    broadcast buffer until empty before exiting, so the event from
    //    step (2) is guaranteed to be written to the recorder's socket.
    // 4. Close the capture sink. A connection that ignores shutdown can retain
    //    a broadcast sender indefinitely, so this final drain is bounded too.
    //
    // Without this, the trailing `LlmRequest` event for whichever response
    // the helper completed last is silently lost on runtime drop. Without the
    // final bound, one provider keep-alive connection can also outlive the child
    // and leave the launcher (and therefore its REST session) running forever.
    proxy_task.abort();
    let _ = proxy_task.await;
    mitm_connection_tracker.close();
    if let Err(error) = tokio::time::timeout(
        RAW_MITM_SHUTDOWN_DRAIN_TIMEOUT,
        mitm_connection_tracker.wait(),
    )
    .await
    {
        tracing::warn!(
            %error,
            "raw TLS MITM connection drain timed out; pending exchanges may be lost"
        );
    }
    // 2b. Wait, bounded, for the limit recorder's database writes (Account
    //     Limits Dashboard AL2b). The connection handlers spawn them off the
    //     response path, so the drained handlers above may have left the
    //     last response's write running; a one-prompt session exits right
    //     after that response and would otherwise lose it. The agent's exit
    //     code is already fixed, and a write the bound cuts off is only
    //     logged.
    if let Some(recorder) = &account_limit_recorder {
        if !recorder.drain(RAW_MITM_ACCOUNT_LIMITS_DRAIN_TIMEOUT).await {
            tracing::warn!(
                bound_ms = RAW_MITM_ACCOUNT_LIMITS_DRAIN_TIMEOUT.as_millis() as u64,
                "account limit writes did not finish before the drain bound; the latest \
                 limit observations may be lost"
            );
        }
    }
    if let Some((shutdown_handle, server_join)) = notification_server_handle {
        shutdown_handle.shutdown.cancel();
        shutdown_handle.client_tracker.close();
        if let Err(error) = tokio::time::timeout(
            RAW_MITM_SHUTDOWN_DRAIN_TIMEOUT,
            shutdown_handle.client_tracker.wait(),
        )
        .await
        {
            tracing::warn!(
                %error,
                "notification socket client drain timed out; queued events may be lost"
            );
        }
        server_join.abort();
        let _ = server_join.await;
    }
    finish_capture_log(capture_tx, capture_task, RAW_MITM_SHUTDOWN_DRAIN_TIMEOUT).await?;
    // 5. Ship the drained exchanges' LLM spans (bounded, like every drain
    //    here): the exporter batches on a timer, so the last turn's spans
    //    would otherwise still be queued when this process exits.
    if let Some(telemetry) = &telemetry_for_shutdown {
        if !telemetry.flush(RAW_MITM_SHUTDOWN_DRAIN_TIMEOUT).await {
            tracing::warn!("OpenTelemetry flush timed out; the last LLM spans may be lost");
        }
    }
    // After the drain above, every exchange that completed is in the ledger.
    if let Some(ledger) = account_cache_ledger {
        ledger.write_summary(&out_dir.join(CACHE_AFFINITY_SUMMARY_FILE))?;
    }

    Ok(exit_code)
}

/// Test hook: with `AH_LLM_API_PROXY_TEST_PANIC_TRIGGER` naming a file, a
/// thread of this process panics once that file appears, so a test can make
/// the wrapper panic while the agent runs
/// (`capture_wrapper_logs_and_panics_reach_the_log_file_not_the_agents_terminal`
/// in `ah-cli`). Unset, as in every real launch, it does nothing. Compiled
/// only into a build with debug assertions (development and test builds):
/// the release build that ships has neither the hook nor its variable.
#[cfg(debug_assertions)]
fn spawn_test_panic_trigger() {
    let Some(trigger) = test_panic_trigger(|name| std::env::var_os(name)) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("test-panic-trigger".to_string())
        .spawn(move || {
            while !trigger.exists() {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            panic!("injected capture-wrapper panic (AH_LLM_API_PROXY_TEST_PANIC_TRIGGER)");
        });
}

/// A build without debug assertions has no test hooks.
#[cfg(not(debug_assertions))]
fn spawn_test_panic_trigger() {}

/// The file the test hook `AH_LLM_API_PROXY_TEST_PANIC_TRIGGER` names, as
/// `var` reads the environment.
#[cfg(debug_assertions)]
fn test_panic_trigger(var: impl FnOnce(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    var("AH_LLM_API_PROXY_TEST_PANIC_TRIGGER").map(PathBuf::from)
}

/// Adopt the inherited descriptor `fd` (`raw-tls-mitm-launch --listen-fd`)
/// as the MITM's listener: it must be a listening TCP socket bound to a
/// loopback address, which `ah` bound outside the macOS sandbox
/// (MACSB-AREQ2, `specs/Sandboxing/Local-Sandboxing-on-macOS.md`). The
/// descriptor is marked close-on-exec, so the agent this wrapper starts does
/// not inherit the listener.
///
/// # Errors
///
/// When `fd` is not such a socket, or on platforms without inheritable
/// descriptors.
#[cfg(unix)]
fn inherited_loopback_listener(fd: i32) -> std::io::Result<tokio::net::TcpListener> {
    use std::os::fd::FromRawFd as _;
    let invalid = |why: &str| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("--listen-fd {fd}: {why}"),
        )
    };
    if fd <= 2 {
        return Err(invalid("not an inherited descriptor"));
    }
    // SAFETY: `fcntl` on an arbitrary descriptor number only reads or sets
    // its flags; an unused number fails with `EBADF`.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let socket_option = |option: libc::c_int| -> std::io::Result<libc::c_int> {
        let mut value: libc::c_int = 0;
        let mut length = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: `value` and `length` are valid for writes of the sizes
        // passed; a descriptor that is not a socket fails with `ENOTSOCK`.
        let result = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                option,
                std::ptr::addr_of_mut!(value).cast(),
                &mut length,
            )
        };
        if result < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(value)
        }
    };
    if socket_option(libc::SO_TYPE)? != libc::SOCK_STREAM {
        return Err(invalid("not a stream socket"));
    }
    // SAFETY: as above.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is an open stream socket that this process inherited for
    // this purpose and nothing else in it owns.
    let listener = unsafe { std::net::TcpListener::from_raw_fd(fd) };
    // An unbound socket reports the unspecified address and is refused.
    let address = listener.local_addr()?;
    if !address.ip().is_loopback() {
        return Err(invalid(&format!(
            "bound to {address}, not to a loopback address"
        )));
    }
    // Whether it listens is asked where the platform can answer: macOS
    // cannot report `SO_ACCEPTCONN` (`ENOPROTOOPT`), and the sandbox there
    // refuses a `listen(2)` that would make sure. A bound socket that does
    // not listen fails the MITM's first `accept(2)`, so the agent reaches
    // nothing either way.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if socket_option(libc::SO_ACCEPTCONN)? == 0 {
        return Err(invalid("not a listening socket"));
    }
    listener.set_nonblocking(true)?;
    tokio::net::TcpListener::from_std(listener)
}

#[cfg(not(unix))]
fn inherited_loopback_listener(fd: i32) -> std::io::Result<tokio::net::TcpListener> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!("--listen-fd {fd}: inherited listeners are supported on Unix only"),
    ))
}

fn expand_child_env_templates(
    templates: &[String],
    mitm_addr: SocketAddr,
) -> Result<Vec<(String, String)>, std::io::Error> {
    let mut assignments = Vec::new();
    for template in templates {
        let (key, value) = template.split_once('=').ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid --child-env-template '{template}', expected KEY=VALUE"),
            )
        })?;
        let key = key.trim();
        if key.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid --child-env-template '{template}', environment key is empty"),
            ));
        }
        let expanded = value
            .replace("{mitm_addr}", &mitm_addr.to_string())
            .replace("{mitm_host}", &mitm_addr.ip().to_string())
            .replace("{mitm_port}", &mitm_addr.port().to_string())
            .replace("{mitm_url}", &format!("https://{mitm_addr}"));
        assignments.push((key.to_string(), expanded));
    }
    Ok(assignments)
}

/// Owns the proxy's in-process server-owned per-command allowlist for the native
/// SSH-Remote-Sessions path (Proxy-Driven-Command-Routing). Holds the shared
/// [`Allowlist`](ah_cmdtrace_allowlist::Allowlist) (the MITM response path inserts
/// declared tool commands into it; the agent's shim consumes matches from it over
/// the socket), the socket path exported to the agent as
/// `AH_CMDTRACE_ALLOWLIST_SOCKET`, and the resources that keep the socket server
/// alive for the agent's lifetime (the shutdown sender and the temp dir holding
/// the short socket path). @spec specs/Proxy-Driven-Command-Routing.md
struct NativeAllowlistService {
    /// The authoritative allowlist, shared with the socket server and the MITM.
    allowlist: ah_command_trace_server::SharedAllowlist,
    /// The unix-socket path exported to the agent as `AH_CMDTRACE_ALLOWLIST_SOCKET`.
    socket_path: PathBuf,
    /// Dropping this stops the [`CommandTraceServer`](ah_command_trace_server::CommandTraceServer)
    /// accept loop when the wrapper returns.
    _shutdown: tokio::sync::oneshot::Sender<()>,
    /// Keeps the (short) socket directory alive; dropped on wrapper exit.
    _dir: tempfile::TempDir,
}

/// Bind an in-process [`CommandTraceServer`](ah_command_trace_server::CommandTraceServer)
/// with a fresh server-owned allowlist and return a [`NativeAllowlistService`]
/// once the socket is routable. Mirrors the ACP client's
/// `start_allowlist_service` (crates/ah-agents/src/acp_session.rs): the same
/// shared `Allowlist` answers the agent shim's atomic `AllowlistMatchConsume`
/// RPCs (consume-on-match) and this process's in-process `insert`s from the MITM.
/// The socket lives in a short-lived temp dir to dodge the unix-socket path-length
/// limit. Bounded bind wait so a bind failure falls back to route-everything
/// rather than hanging launch.
async fn start_native_allowlist_service()
-> Result<NativeAllowlistService, Box<dyn std::error::Error>> {
    use ah_command_trace_server::CommandTraceServer;

    let dir = tempfile::Builder::new().prefix("ah-cmdtrace-allowlist-").tempdir()?;
    let socket_path = dir.path().join("allowlist.sock");

    let allowlist: ah_command_trace_server::SharedAllowlist =
        Arc::new(Mutex::new(ah_cmdtrace_allowlist::Allowlist::new()));

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let mut server = CommandTraceServer::new(&socket_path).with_allowlist(Arc::clone(&allowlist));
    // The allowlist ops are answered by the server's own authority; no other
    // request is expected on this socket, so the user handler is a no-op.
    let handler = move |_req: ah_command_trace_proto::Request| async move {
        None::<ah_command_trace_proto::Response>
    };
    tokio::spawn(async move {
        if let Err(err) = server.run(handler, shutdown_rx).await {
            tracing::warn!(error = %err, "native allowlist socket server exited with error");
        }
    });

    let mut bound = false;
    for _ in 0..200 {
        if socket_path.exists() {
            bound = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    if !bound {
        return Err(format!(
            "native allowlist socket {} did not bind within timeout",
            socket_path.display()
        )
        .into());
    }

    Ok(NativeAllowlistService {
        allowlist,
        socket_path,
        _shutdown: shutdown_tx,
        _dir: dir,
    })
}

enum Redirector {
    Native {
        shim_path: PathBuf,
        /// Literal `IP:port=MITM` rules for the origins resolved at launch
        /// (`AH_CMDTRACE_CONNECT_REDIRECTS`).
        redirect_rule: String,
        /// `host:port=MITM` rules for every routed host
        /// (`AH_CMDTRACE_CONNECT_REDIRECT_HOSTS`): the shim also redirects
        /// the addresses the agent's own lookups return for those hosts,
        /// which a provider's DNS may answer differently from the launch-time
        /// resolution (`node_connect_redirect_rules` gives the Node shim the
        /// same hosts).
        redirect_hosts: String,
    },
    Node {
        shim_path: PathBuf,
        redirect_rules: String,
    },
}

impl Redirector {
    fn metadata(&self) -> serde_json::Value {
        match self {
            Redirector::Native {
                shim_path,
                redirect_rule,
                redirect_hosts,
            } => serde_json::json!({
                "mode": "native",
                "shim": shim_path,
                "redirect_rules": redirect_rule,
                "redirect_hosts": redirect_hosts,
            }),
            Redirector::Node {
                shim_path,
                redirect_rules,
            } => serde_json::json!({
                "mode": "node",
                "shim": shim_path,
                "redirect_rules": redirect_rules,
            }),
        }
    }

    fn inject(&self, child: &mut tokio::process::Command) {
        match self {
            Redirector::Native {
                shim_path,
                redirect_rule,
                redirect_hosts,
            } => {
                for (key, value) in native_connect_redirect_env(redirect_rule, redirect_hosts) {
                    child.env(key, value);
                }
                child.env("AH_CMDTRACE_CONNECT_REDIRECT_SHIM", shim_path);
                // AH_CMDTRACE_SOCKET / AH_CMDTRACE_LOG propagate from the
                // recorder. Stripping them blocked the agent's shim from
                // reporting CommandStart/Chunk events back to the AHR event
                // fusion layer (see specs/AHR-Event-Fusion.md).
                inject_command_trace_shim(child, shim_path);
            }
            Redirector::Node {
                shim_path,
                redirect_rules,
            } => {
                // Node-redirector agents handle connect(2) redirection in JS
                // (`ah_node_connect_redirect.cjs`), at Node's
                // net.Socket.connect, before TLS. This arm does not inject
                // the native LD_PRELOAD / DYLD_INSERT_LIBRARIES shim and sets
                // no native redirect rule, but it does not strip the shim
                // either: when this wrapper runs under the command-trace shim
                // (a recorded session), the shim's auto-propagation carries it
                // into the agent and every process below it (see the
                // comment at the `--shim`/`--node-connect-shim` check in
                // `run_raw_tls_mitm_launch`). Inside a Node process
                // on Linux the shim stays inert (the `child_process.fork` IPC
                // race); a non-Node descendant runs it fully, so it is traced
                // and, under `AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED`, its
                // non-local connects are refused, as no rule redirects them.
                // An image that drops the preload (a SIP-protected macOS
                // binary, a static executable) carries neither shim. AHR
                // event fusion receives `LlmRequest` events for these agents
                // through the TLS MITM observation path (AHR-Event-Fusion.md).
                child
                    .env("AH_NODE_CONNECT_REDIRECTS", redirect_rules)
                    .env("NODE_OPTIONS", prepend_node_require(shim_path));
            }
        }
    }
}

fn native_connect_redirect_env(
    redirect_rule: &str,
    redirect_hosts: &str,
) -> Vec<(&'static str, String)> {
    // The shim propagates into every subprocess the agent spawns, on every
    // platform, so AHR event fusion (specs/AHR-Event-Fusion.md) can correlate
    // file writes and tool executions with LLM requests and the live
    // Anti-Halting Monitor sees what the agent's shells run. On macOS this
    // once stopped at the agent (`AH_CMDTRACE_DISABLE_AUTO_PROPAGATION` and
    // `AH_CMDTRACE_HIDE_PRELOAD_ENV`), because the arm64 dylib propagated into
    // Apple's arm64e tools (e.g. `/bin/sh`) made dyld kill them. The
    // propagation hooks now withhold the shim from any image that cannot take
    // it (`exec_image_compat`) and execute stackable-hooks' drop-in
    // replacement for a protected system binary (`AH_SANDBOX_TOOLS_DIR`,
    // specs/Command-Execution-Tracing.md § 7), so nothing is scoped.
    let mut env = vec![("AH_CMDTRACE_CONNECT_REDIRECTS", redirect_rule.to_string())];
    // The literal rules cover the addresses the launch resolved; the host
    // rules cover whatever the agent's own lookups return later, IPv4 and
    // IPv6, for a provider host whose DNS rotates its answers
    // (`crates/ah-command-trace-shim/src/net_redirect.rs`).
    if !redirect_hosts.is_empty() {
        env.push((
            "AH_CMDTRACE_CONNECT_REDIRECT_HOSTS",
            redirect_hosts.to_string(),
        ));
    }
    env
}

/// SBI-M4b: decide whether to wrap the agent launch in the `ah agent
/// static-supervise` ptrace execve-supervisor and, if so, produce the wrapped
/// command.
///
/// Wraps IFF ALL hold:
///   * the agent binary (`command[0]`, resolved on `PATH` if bare) is
///     LD_PRELOAD-immune — no `PT_INTERP` (static / static-pie / Go);
///   * remote command routing is active (`AH_REMOTE_COMMAND_EXEC_SOCKET` set in
///     this wrapper's env — the agent would otherwise inherit it);
///   * allowlist mode is on (`allowlist_mode`, i.e. this proxy owns/exports
///     `AH_CMDTRACE_ALLOWLIST_SOCKET`), OR the socket is already in the env.
///
/// When wrapped, the result is
/// `[<ah>, agent, static-supervise, --, <orig command…>]`, where `<ah>` is
/// resolved from `AH_CMDTRACE_AH_PATH` (the recorder threads the launcher's own
/// `ah` path here) or `AH_CLI_BIN`, falling back to a bare `ah`. NO
/// `--pty-slave-fd`: this wrapper already inherited the recorder PTY as its
/// stdio, so the supervisor inherits it too and must NOT `setsid` (job control).
///
/// Otherwise the command is returned UNCHANGED — dynamically-linked agents keep
/// the byte-identical `LD_PRELOAD` path and never enter the supervisor.
fn maybe_wrap_static_supervise(command: Vec<String>, allowlist_mode: bool) -> Vec<String> {
    if command.is_empty() {
        return command;
    }

    // Gate 2: remote command routing must be active.
    let remote_routing =
        std::env::var_os("AH_REMOTE_COMMAND_EXEC_SOCKET").is_some_and(|v| !v.is_empty());
    // Gate 3: allowlist mode (owned this run, or already present in the env).
    let allowlist = allowlist_mode
        || std::env::var_os("AH_CMDTRACE_ALLOWLIST_SOCKET").is_some_and(|v| !v.is_empty());
    if !remote_routing || !allowlist {
        return command;
    }

    // Gate 1: the agent binary must be LD_PRELOAD-immune (no PT_INTERP). Resolve
    // a bare program name on PATH so the ELF sniff reads the real file.
    let program_path = std::env::var_os("PATH")
        .and_then(|path_var| resolve_program_on_path_var(&command[0], &path_var))
        .unwrap_or_else(|| command[0].clone());
    if !ah_static_inject::is_ld_preload_immune_resolving_wrappers(std::path::Path::new(
        &program_path,
    )) {
        return command; // dynamic agent → UNCHANGED direct launch
    }

    let ah_bin = std::env::var("AH_CMDTRACE_AH_PATH")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var("AH_CLI_BIN").ok().filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| "ah".to_string());

    // SBI-H4 selection: `AH_STATIC_SYSCALL_INTERCEPTION_METHOD=hybrid` opts into
    // the hybrid inject+body-patch+backstop launcher (`static-hybrid`); anything
    // else (incl. unset) keeps the SHIPPED, DEFAULT external ptrace supervisor
    // (`static-supervise`). The hybrid subcommand falls back loudly to the
    // supervisor / ACP internally if arming fails, so the default path is never
    // silently replaced. `ah-cli` resolves the config knob (CLI flag > env >
    // TOML > default `supervisor`) and exports the canonical env var; this proxy
    // is an `ah`-launched subprocess and inherits it. The pre-promotion
    // `AH_STATIC_INTERCEPT` name is kept as a one-line back-compat fallback
    // (deprecated; never released).
    let method = std::env::var("AH_STATIC_SYSCALL_INTERCEPTION_METHOD")
        .ok()
        .or_else(|| std::env::var("AH_STATIC_INTERCEPT").ok());
    let subcommand = match method.as_deref() {
        Some("hybrid") => "static-hybrid",
        _ => "static-supervise",
    };

    tracing::info!(
        agent = %command[0],
        ah = %ah_bin,
        mode = subcommand,
        "SBI-M4b/H4: agent is LD_PRELOAD-immune under remote+allowlist routing — \
         wrapping launch in `ah agent {subcommand}`"
    );

    let mut wrapped = Vec::with_capacity(command.len() + 4);
    wrapped.push(ah_bin);
    wrapped.push("agent".to_string());
    wrapped.push(subcommand.to_string());
    wrapped.push("--".to_string());
    wrapped.extend(command);
    wrapped
}

fn native_hide_preload_skip_count(program: &str) -> usize {
    native_hide_preload_skip_count_with_path_var(program, std::env::var_os("PATH").as_deref())
}

fn native_hide_preload_skip_count_with_path_var(
    program: &str,
    path_var: Option<&std::ffi::OsStr>,
) -> usize {
    if is_agent_harbor_wrapper(program) {
        return 2;
    }
    if has_sibling_binary_wrapper(program)
        || path_var
            .and_then(|path_var| resolve_program_on_path_var(program, path_var))
            .is_some_and(|path| has_sibling_binary_wrapper(&path))
    {
        return 1;
    }
    0
}

fn is_agent_harbor_wrapper(program: &str) -> bool {
    std::path::Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name == "ah" || name == "ah.exe")
        .unwrap_or(false)
}

fn has_sibling_binary_wrapper(program: &str) -> bool {
    let path = std::path::Path::new(program);
    let Some(parent) = path.parent() else {
        return false;
    };
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    parent.join(format!(".{name}-wrapped")).is_file()
}

fn resolve_program_on_path_var(program: &str, path_var: &std::ffi::OsStr) -> Option<String> {
    let program_path = std::path::Path::new(program);
    if program_path.components().count() != 1 {
        return None;
    }

    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

fn node_connect_redirect_rules(
    origins: &[SocketAddr],
    routes: &HashMap<String, MitmRoute>,
    mitm_addr: SocketAddr,
) -> String {
    let mut rules =
        origins.iter().map(|origin| format!("{origin}={mitm_addr}")).collect::<Vec<_>>();
    rules.extend(route_host_redirect_rules(origins, routes, mitm_addr));
    rules.join(",")
}

/// One `host:port=MITM` rule for each routed host, sorted: on the origins'
/// port (443 without origins), and on 443 as well when that port differs. A
/// route key that names its own port keeps just that port. Both connect
/// shims take this form: the Node shim matches it against the host a
/// `net.Socket` dials, the native shim against the addresses the process's
/// `getaddrinfo(3)` returned for the host. A key that is not a DNS name or
/// an IPv4 literal (with an optional port) is left out: the native shim
/// refuses its whole host-rule set over one malformed rule, and an IP
/// literal is already covered by the literal origins.
fn route_host_redirect_rules(
    origins: &[SocketAddr],
    routes: &HashMap<String, MitmRoute>,
    mitm_addr: SocketAddr,
) -> Vec<String> {
    let port = origins.first().map(SocketAddr::port).unwrap_or(443);
    let mut endpoints = std::collections::BTreeSet::new();
    for host in routes.keys() {
        let host = host.trim().trim_end_matches('.');
        let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        {
            continue;
        }
        let endpoint = route_host_endpoint(host, port);
        if endpoint.len() == host.len() {
            // The key carried its own port.
            endpoints.insert(endpoint);
            continue;
        }
        endpoints.insert(endpoint);
        if port != 443 {
            endpoints.insert(format!("{host}:443"));
        }
    }
    endpoints
        .into_iter()
        .map(|endpoint| format!("{endpoint}={mitm_addr}"))
        .collect()
}

fn route_host_endpoint(host: &str, port: u16) -> String {
    let host = host.trim().trim_end_matches('.');
    if host
        .rsplit_once(':')
        .and_then(|(_, maybe_port)| maybe_port.parse::<u16>().ok())
        .is_some()
    {
        host.to_string()
    } else {
        format!("{host}:{port}")
    }
}

fn prepend_node_require(path: &std::path::Path) -> std::ffi::OsString {
    let mut value = std::ffi::OsString::from(format!("--require={}", path.display()));
    if let Some(existing) = std::env::var_os("NODE_OPTIONS") {
        value.push(" ");
        value.push(existing);
    }
    value
}

/// The asynchronous question rewrite flags (`specs/Active-Proxy.md`
/// § "Asynchronous question rewrite", AP-AREQ1). They override the
/// `AH_ACTIVE_PROXY_REWRITE_SYNC_QUESTIONS*` environment key by key.
#[derive(clap::Args, Debug, Clone, Default)]
struct QuestionRewriteCliArgs {
    /// Rewrite blocking question tool calls into a shell call of the
    /// asynchronous question command. Off by default.
    #[arg(long = "rewrite-sync-questions")]
    rewrite_sync_questions: bool,
    /// A question tool to rewrite; repeat. Replaces the default list
    /// (AskUserQuestion, ask_question, request_user_input).
    #[arg(long = "rewrite-sync-questions-tool", value_name = "NAME", action = clap::ArgAction::Append)]
    rewrite_sync_questions_tool: Vec<String>,
    /// The command the rewritten call runs (default `fleet-ask submit-from-tool`).
    #[arg(long = "rewrite-sync-questions-target-cmd", value_name = "CMD")]
    rewrite_sync_questions_target_cmd: Option<String>,
    /// An extra argument given to the target command before `--tool`; repeat.
    #[arg(
        long = "rewrite-sync-questions-extra-arg",
        value_name = "ARG",
        action = clap::ArgAction::Append,
        allow_hyphen_values = true
    )]
    rewrite_sync_questions_extra_arg: Vec<String>,
    /// How the question reaches the target command: `auto` (a payload file
    /// when this proxy launched the agent on its host, else a here-document),
    /// `file` or `heredoc`.
    #[arg(long = "rewrite-sync-questions-payload", value_name = "MODE")]
    rewrite_sync_questions_payload: Option<String>,
    /// Absolute directory for payload files (default `/tmp`).
    #[arg(long = "rewrite-sync-questions-payload-dir", value_name = "DIR")]
    rewrite_sync_questions_payload_dir: Option<String>,
    /// Where decisions are recorded (default
    /// `<out-dir>/question-rewrite-ledger.jsonl`).
    #[arg(long = "rewrite-sync-questions-ledger", value_name = "PATH")]
    rewrite_sync_questions_ledger: Option<PathBuf>,
}

impl QuestionRewriteCliArgs {
    /// The session's question rewriter, or `None` when it is off.
    /// `agent_host`: this proxy launched the agent on its own host.
    fn rewriter(
        &self,
        default_dir: Option<&std::path::Path>,
        agent_host: bool,
    ) -> Result<
        Option<std::sync::Arc<llm_api_proxy::question_rewrite::QuestionRewriter>>,
        Box<dyn std::error::Error>,
    > {
        let cli = ah_config_types::active_proxy::RewriteSyncQuestionsConfig {
            enabled: self.rewrite_sync_questions.then_some(true),
            tools: (!self.rewrite_sync_questions_tool.is_empty())
                .then(|| self.rewrite_sync_questions_tool.clone()),
            target_cmd: self.rewrite_sync_questions_target_cmd.clone(),
            extra_args: (!self.rewrite_sync_questions_extra_arg.is_empty())
                .then(|| self.rewrite_sync_questions_extra_arg.clone()),
            payload: self.rewrite_sync_questions_payload.as_deref().map(str::parse).transpose()?,
            payload_dir: self.rewrite_sync_questions_payload_dir.clone(),
        };
        Ok(llm_api_proxy::question_rewrite::rewriter_from_launch(
            cli,
            |key| std::env::var(key).ok(),
            self.rewrite_sync_questions_ledger.clone(),
            default_dir,
            agent_host,
        )?)
    }
}

struct RawTlsMitmRunConfig {
    port: u16,
    host: String,
    ca_cert: PathBuf,
    ca_key: PathBuf,
    route_args: Vec<String>,
    upstream_ca_cert: Option<PathBuf>,
    enable_http2: bool,
    notification_socket: Option<PathBuf>,
    overload: llm_api_proxy::overload::OverloadPolicy,
    question_rewrite: QuestionRewriteCliArgs,
}

async fn run_raw_tls_mitm(config: RawTlsMitmRunConfig) -> Result<(), Box<dyn std::error::Error>> {
    let RawTlsMitmRunConfig {
        port,
        host,
        ca_cert,
        ca_key,
        route_args,
        upstream_ca_cert,
        enable_http2,
        notification_socket,
        overload,
        question_rewrite,
    } = config;
    let question_rewriter = question_rewrite.rewriter(None, false)?;

    let bind_host: IpAddr = host.parse::<IpAddr>().map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid host '{}': {}", host, e),
        )
    })?;
    let routes = parse_mitm_routes(route_args)?;

    // See the raw-tls-mitm-launch entry point: the recorder's reported turn.
    let recorder_turn = llm_api_proxy::otel::RecorderTurn::default();
    // HD-AREQ6: shared by the listener and the socket's provider prober.
    let overload_sequences = llm_api_proxy::overload_sequence::OverloadHoldSequences::default();
    let notification_event_tx = if let Some(socket_path) = notification_socket {
        tracing::info!("Starting notification socket server at {:?}", socket_path);
        let mut server = NotificationSocketServer::bind(&socket_path).await?;
        server.set_recorder_turn(recorder_turn.clone());
        server.set_overload_prober(llm_api_proxy::overload_probe::OverloadProber::new(
            overload_sequences.clone(),
        ));
        let event_tx = server.event_sender();
        tokio::spawn(async move {
            if let Err(e) = server.run().await {
                tracing::error!("Notification socket server error: {}", e);
            }
        });
        Some(event_tx)
    } else {
        None
    };

    let proxy = TlsMitmProxy::bind(TlsMitmConfig {
        listen_addr: SocketAddr::new(bind_host, port),
        ca_cert_path: ca_cert,
        ca_key_path: ca_key,
        routes,
        upstream_ca_cert_path: upstream_ca_cert,
        enable_http2,
        capture_tx: None,
        event_tx: notification_event_tx,
        request_shield_runtime: None,
        response_rehydrator: None,
        // OpenTelemetry, when the launcher handed this listener an enabled
        // `[telemetry.otel]` table; no session secrets are shielded here.
        telemetry: llm_api_proxy::otel::ProxyTelemetry::install_from_env_or_log(
            llm_api_proxy::secret_shielding::telemetry_shield(None),
            recorder_turn,
        ),
        shield_event_tx: None,
        pattern_event_tx: None,
        allowlist: None,
        plaintext_artifacts: None,
        credential_broker: None,
        request_record_tee: None,
        capture_attribution: Default::default(),
        account_cache: Default::default(),
        monitor_bootstrap: None,
        spend_gate: None,
        notification_injector: None,
        task_tracker: None,
        collection_mode: None,
    })
    .await?;
    let proxy = proxy.with_overload_policy(overload).with_overload_sequences(overload_sequences);
    let proxy = match question_rewriter {
        Some(rewriter) => proxy.with_question_rewriter(rewriter),
        None => proxy,
    };
    let actual_addr = proxy.local_addr()?;
    tracing::info!("Raw TLS MITM listener on {}", actual_addr);
    // The MITM forwards the agent's own credentials; it holds no provider key.
    llm_api_proxy::log_events::log_started("raw-tls-mitm", &actual_addr, false);
    #[allow(clippy::disallowed_methods)]
    {
        println!("[llm-api-proxy] Raw TLS MITM listening on {}", actual_addr);
    }
    proxy.run().await?;
    Ok(())
}

fn parse_mitm_routes(
    route_args: Vec<String>,
) -> Result<HashMap<String, MitmRoute>, std::io::Error> {
    let mut routes = HashMap::new();
    for route in route_args {
        let (origin_host, route_value) = route.split_once('=').ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "invalid --route '{}', expected HOST=UPSTREAM_BASE_URL[,backend=CUSTOM_BACKEND_BASE_URL]",
                    route
                ),
            )
        })?;
        let (upstream_base_url, custom_backend_base_url) = match route_value.split_once(",backend=")
        {
            Some((upstream, backend)) => (upstream, Some(backend.to_string())),
            None => (route_value, None),
        };
        routes.insert(
            origin_host.to_string(),
            MitmRoute {
                upstream_base_url: upstream_base_url.to_string(),
                custom_backend_base_url,
            },
        );
    }
    if routes.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "at least one --route HOST=UPSTREAM_BASE_URL is required",
        ));
    }
    Ok(routes)
}

// `captures.ndjson` telemetry: byte-count metadata per exchange, independent of
// the consolidated request-recorder tee. The transparent raw-TLS-MITM path now
// ALSO tees each shielded inference request into
// `request_recorder::RequestRecorder::record` (see `request_record_tee` on
// `TlsMitmConfig` and `tee_request_record` in `mitm.rs`), so the real capture
// path refreshes the agent-request corpus through the SAME single mechanism the
// mock path (chat + amp) uses — closing the two-stacks divergence described in
// specs/Agent-Request-Fixtures.md "Single request-capture mechanism".
// `MitmCapture` still carries only byte counts here (its `Eq` telemetry role is
// unchanged); the body-parsing tee lives on the request path, not this sink.
async fn write_capture_log(
    mut rx: broadcast::Receiver<MitmCapture>,
    path: PathBuf,
) -> Result<(), std::io::Error> {
    let mut file = tokio::fs::File::create(path).await?;
    loop {
        match rx.recv().await {
            Ok(capture) => {
                let line = serde_json::json!({
                    "origin_host": capture.origin_host,
                    "upstream_url": capture.upstream_url,
                    "method": capture.method,
                    "path": capture.path,
                    "status": capture.status,
                    "request_body_bytes": capture.request_body_bytes,
                    "response_body_bytes": capture.response_body_bytes,
                });
                let bytes = serde_json::to_vec(&line).map_err(std::io::Error::other)?;
                file.write_all(&bytes).await?;
                file.write_all(b"\n").await?;
            }
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
    file.flush().await?;
    Ok(())
}

/// Flush the capture sink without allowing a stale MITM connection to keep the
/// launcher alive after its child has exited.
async fn finish_capture_log(
    capture_tx: broadcast::Sender<MitmCapture>,
    mut capture_task: tokio::task::JoinHandle<Result<(), std::io::Error>>,
    timeout_duration: Duration,
) -> Result<(), std::io::Error> {
    drop(capture_tx);
    match tokio::time::timeout(timeout_duration, &mut capture_task).await {
        Ok(join_result) => {
            join_result.map_err(|error| {
                std::io::Error::other(format!("capture log task failed: {error}"))
            })??;
        }
        Err(error) => {
            tracing::warn!(
                %error,
                "raw TLS MITM capture drain timed out; aborting a stale capture sink"
            );
            capture_task.abort();
            let _ = capture_task.await;
        }
    }
    Ok(())
}

fn raw_mitm_notification_subscriber_timeout() -> Duration {
    if std::env::var_os("AH_CMDTRACE_SOCKET").is_some() {
        RAW_MITM_NOTIFICATION_SUBSCRIBER_TIMEOUT_RECORDED
    } else {
        RAW_MITM_NOTIFICATION_SUBSCRIBER_TIMEOUT_STANDALONE
    }
}

async fn wait_for_notification_subscriber(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    timeout_duration: Duration,
    poll_interval: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + timeout_duration;

    loop {
        if tx.receiver_count() > 0 {
            return true;
        }

        if tokio::time::Instant::now() >= deadline {
            return false;
        }

        tokio::time::sleep(poll_interval).await;
    }
}

/// The command-trace shim `raw-tls-mitm-launch` preloads into its child.
///
/// Order: an explicit `--shim`, then `AH_COMMAND_TRACE_SHIM` (both taken as
/// given, even when they name a file other than the shim this process runs
/// under), then the shim already loaded into this process, then the
/// executable's `deps/`. The loaded shim comes before the search so that a
/// launcher started under a session's shim gives its child that same file:
/// propagation then adds nothing and the child loads one copy, where a
/// `deps/` copy beside it made every hook run twice on Linux
/// (`specs/Command-Execution-Tracing.md`, "Several copies of the shim").
fn resolve_command_trace_shim(
    explicit: Option<PathBuf>,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Some(path) = explicit {
        return Ok(path);
    }
    if let Some(path) = std::env::var_os("AH_COMMAND_TRACE_SHIM") {
        return Ok(PathBuf::from(path));
    }
    if let Some(path) = ah_command_trace_proto::shim_artifact::loaded_in_process() {
        return Ok(path);
    }

    let current_exe = std::env::current_exe()?;
    let exe_dir = current_exe.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "current executable has no parent directory",
        )
    })?;
    let mut candidate_dirs = vec![exe_dir.join("deps")];
    if exe_dir.file_name().and_then(|name| name.to_str()) == Some("deps") {
        candidate_dirs.push(exe_dir.to_path_buf());
    }
    for dir in candidate_dirs {
        if let Some(path) = find_shim_in_dir(&dir)? {
            return Ok(path);
        }
    }

    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "command-trace shim not found; pass --shim or set AH_COMMAND_TRACE_SHIM",
    )
    .into())
}

/// Fallback resolution for `--shim` when the caller did not pass an explicit
/// path. The naming convention (including the Windows `ah_command_trace_shim
/// .dll`, which has no `lib` prefix and which the previous hand-rolled
/// `libah_command_trace_shim*` test could never match) is owned by
/// [`ah_command_trace_proto::shim_artifact`] so that this fallback and
/// `ah-cli`'s `scan_for_command_trace_shim` cannot drift apart.
fn find_shim_in_dir(dir: &std::path::Path) -> Result<Option<PathBuf>, std::io::Error> {
    if !dir.is_dir() {
        return Ok(None);
    }
    Ok(ah_command_trace_proto::shim_artifact::find_in_dir(dir))
}

/// Load the interposition shim into the child being launched.
///
/// Unix uses the dynamic loader's preload variables. Windows has NO equivalent
/// environment-variable preload; Detours-based libraries are injected at
/// `CreateProcess` time via `DetourCreateProcessWithDllsW`, which this launcher
/// does not (yet) call — it spawns through `tokio::process::Command`. So on
/// Windows this is deliberately a no-op and the child runs WITHOUT the shim.
///
/// That is currently harmless for the agents this proxy captures on Windows,
/// because none of them depend on the shim for redirection: Claude is pointed at
/// the MITM with `ANTHROPIC_BASE_URL`, Codex/Grok/AntiGravity with
/// `HTTPS_PROXY`/`OPENAI_BASE_URL`, and the Node clients use the
/// `NODE_OPTIONS` connect shim (the [`Redirector::Node`] arm, which never calls
/// this function). It DOES mean Windows gets no command-trace events and no
/// native `connect()` redirection from the shim — and the shim itself has no
/// Windows connect backend to offer yet either
/// (`crates/ah-command-trace-shim/src/lib.rs` gates `net_redirect`/`posix` to
/// macOS+Linux, and `platform/windows.rs::initialize_shim` marks the
/// connect-redirect branch as an unimplemented TODO). Wiring one requires BOTH
/// halves: a Detours spawn here and Winsock `connect`/`WSAConnect` hooks there.
fn inject_command_trace_shim(command: &mut tokio::process::Command, shim_path: &std::path::Path) {
    #[cfg(target_os = "linux")]
    {
        let value = prepend_env_path("LD_PRELOAD", shim_path);
        command.env("LD_PRELOAD", value);
    }

    #[cfg(target_os = "macos")]
    {
        let value = prepend_env_path("DYLD_INSERT_LIBRARIES", shim_path);
        command.env("DYLD_INSERT_LIBRARIES", value);
    }

    // Silence unused-parameter warnings on platforms with no preload mechanism.
    // The function is still called from cross-platform code.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = command;
        let _ = shim_path;
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn prepend_env_path(name: &str, path: &std::path::Path) -> std::ffi::OsString {
    let mut value = std::ffi::OsString::from(path.as_os_str());
    if let Some(existing) = std::env::var_os(name) {
        value.push(":");
        value.push(existing);
    }
    value
}

/// Run as a proxy server for forwarding to real LLM APIs
#[allow(clippy::too_many_arguments)] // Function mirrors CLI shape for clarity
async fn run_proxy_server(
    port: u16,
    host: String,
    provider: Option<String>,
    api_key: Option<String>,
    request_log_path: Option<PathBuf>,
    log_headers: bool,
    log_body: bool,
    log_responses: bool,
    minimize_logs: bool,
    notification_socket: Option<PathBuf>,
    backends: Option<Vec<String>>,
    no_session_affinity: bool,
    client_auth_config: Option<llm_api_proxy::client_auth::ClientAuthConfig>,
    session_idle_timeout_seconds: u64,
    session_max_lifetime_seconds: u64,
    capture_all_llm_requests: bool,
    overload_policy: llm_api_proxy::overload::OverloadPolicy,
    llm_traffic: LlmTrafficArgs,
    proxy_silence: ProxySilenceArgs,
    admin: AdminArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    tracing::info!("Starting LLM API Proxy server on port {}", port);
    // HD-AREQ5: resolved before anything binds, so a granted session that asks
    // for the traffic capture is refused rather than started without it. The
    // forwarding proxy has no trust-class flag: the class is the environment's.
    let llm_traffic_capture = llm_traffic.resolve(
        &ah_config_types::session_trust::SessionTrustClass::for_session(
            ah_config_types::session_trust::third_party_grant_presence_from_env(),
        ),
    )?;
    if llm_traffic_capture.is_some() && notification_socket.is_none() {
        tracing::warn!(
            "--record-llm-traffic-in-ahr without --notification-socket: there is no recorder \
             to hand the traffic to, so none is captured"
        );
    }
    // HD-AREQ2: switched separately (on by default since HD-AREQ8), and
    // resolved here for the same reason — an
    // unusable threshold must not start a session that is silently unwatched.
    let proxy_silence_policy = proxy_silence.policy()?;
    if proxy_silence_policy.is_some() && notification_socket.is_none() {
        tracing::warn!(
            "--proxy-silence-threshold without --notification-socket: there is no recorder to \
             raise a silence incident with, so the session is not watched"
        );
    }
    tracing::info!("Host bind address: {}", host);
    tracing::info!("Mode: Live proxy to real LLM APIs");
    tracing::info!("Target provider: {:?}", provider);

    // Check if API key is configured (either from command line or environment)
    let provider_name = provider.as_deref().unwrap_or("openai");
    let api_key_configured = api_key.is_some()
        || match provider_name {
            "anthropic" => std::env::var("ANTHROPIC_API_KEY").is_ok(),
            "openai" => std::env::var("OPENAI_API_KEY").is_ok(),
            "openrouter" => std::env::var("OPENROUTER_API_KEY").is_ok(),
            _ => false,
        };
    tracing::info!("API key configured: {}", api_key_configured);

    tracing::info!("Request log path: {:?}", request_log_path);
    tracing::info!("Log headers: {}", log_headers);
    tracing::info!("Log body: {}", log_body);
    tracing::info!("Log responses: {}", log_responses);
    tracing::info!("Configured local backend URLs: {:?}", backends);

    // Set logging environment variables
    if let Some(log_path) = &request_log_path {
        std::env::set_var("REQUEST_LOG_TEMPLATE", log_path);
        tracing::info!("Set REQUEST_LOG_TEMPLATE={}", log_path.display());
    }

    // Set logging policy flags
    std::env::set_var(
        "LLM_API_PROXY_LOG_HEADERS",
        if log_headers { "true" } else { "false" },
    );
    std::env::set_var(
        "LLM_API_PROXY_LOG_BODY",
        if log_body { "true" } else { "false" },
    );
    std::env::set_var(
        "LLM_API_PROXY_LOG_RESPONSES",
        if log_responses { "true" } else { "false" },
    );

    // Create proxy configuration for live proxying
    let mut config = ProxyConfig::default();
    config.server.host = host.clone();
    config.server.port = port;
    config.server.session_idle_timeout_seconds = session_idle_timeout_seconds;
    config.server.session_max_lifetime_seconds = session_max_lifetime_seconds;
    config.scenario.enabled = false; // Disable scenario mode
    config.overload = overload_policy;
    config.routing.default_provider = provider.unwrap_or_else(|| "openai".to_string());
    config.scenario.minimize_logs = minimize_logs;
    if let Some(auth) = admin.auth_config() {
        config.admin = auth;
    }
    if let Some(addr) = admin.admin_listen {
        config.server.admin_listen = Some(addr);
    }
    // Loaded before anything binds: an admin token file that does not load
    // is a start failure, never an open or silently disabled surface.
    let admin_listen = config.server.admin_listen;
    let admin_auth = load_admin_auth(&config.admin, admin_listen)?;

    // The listener is judged before anything binds or starts: the admin
    // surface's token modes first (their own refusal), then who may spend
    // the provider key and backends (`llm_api_proxy::client_auth`). A client
    // token file that does not load is a start failure, never an open proxy.
    let bind_host: IpAddr = host.parse::<IpAddr>().map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid host '{}': {}", host, e),
        )
    })?;
    let addr = SocketAddr::new(bind_host, port);
    llm_api_proxy::admin::validate_plain_main_listener(&admin_auth, &addr).map_err(|error| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, error.to_string())
    })?;
    llm_api_proxy::client_auth::validate_listener(client_auth_config.as_ref(), &addr).map_err(
        |error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error.to_string()),
    )?;
    let client_auth = Arc::new(match &client_auth_config {
        // Displayed, not debug-printed: the message names the file and the fix.
        Some(config) => config.load().map_err(|error| error.to_string())?,
        None => llm_api_proxy::client_auth::ClientAuth::open(),
    });
    tracing::info!(
        mode = client_auth_config.as_ref().map_or("loopback-only", |config| config.mode_name()),
        "client authentication"
    );

    // Configure local inference backends.
    if let Some(backend_urls) = backends {
        if !backend_urls.is_empty() {
            tracing::info!(
                "Configuring {} local inference backends",
                backend_urls.len()
            );
            let backend_configs: Vec<llm_api_proxy::config::BackendConfig> = backend_urls
                .into_iter()
                .enumerate()
                .map(|(i, url)| llm_api_proxy::config::BackendConfig {
                    name: format!("backend-{}", i + 1),
                    url,
                    health_endpoint: None,
                })
                .collect();
            config.backends = Some(llm_api_proxy::config::BackendsConfig {
                backends: backend_configs,
                health_check_interval_secs: 10,
                session_affinity: !no_session_affinity,
            });
            tracing::info!(
                "Local backend routing enabled; unmatched requests will fall through to provider '{}'",
                config.routing.default_provider
            );
        }
    }

    // Override API key if provided via command line
    if let Some(api_key) = api_key {
        if let Some(provider_config) = config.providers.get_mut(&config.routing.default_provider) {
            provider_config.api_key = Some(api_key);
        }
    }

    // The recorder's current `ah.turn`, which it reports over the
    // notification socket bound below; the LLM spans parent under it.
    let recorder_turn = llm_api_proxy::otel::RecorderTurn::default();

    // Any provider the proxy can route to with its own key spends that key
    // for whoever reaches it (`llm_proxy_exposed`), not only the default one.
    let holds_provider_key =
        api_key_configured || config.providers.values().any(|provider| provider.api_key.is_some());

    // Create the proxy
    tracing::info!("Creating proxy in live mode");
    let proxy = match LlmApiProxy::new(config).await {
        Ok(p) => {
            tracing::info!("Proxy created successfully");
            let mut p = p;
            if let Some(policy) = &llm_traffic_capture {
                p.set_exchange_monitors(p.exchange_monitors().clone().with_capture(Arc::new(
                    llm_api_proxy::traffic_capture::LlmTrafficCapture::new(policy, ""),
                )));
            }
            // OpenTelemetry: export this proxy's LLM spans when the launcher
            // handed it an enabled `[telemetry.otel]` table
            // (`specs/OpenTelemetry-Observability-Export.md`). This proxy
            // shields no session secrets, so the telemetry scanner runs the
            // pattern backstop and the URL-credential stripper only.
            if let Some(telemetry) = llm_api_proxy::otel::ProxyTelemetry::install_from_env_or_log(
                llm_api_proxy::secret_shielding::telemetry_shield(None),
                recorder_turn.clone(),
            ) {
                p.set_telemetry(telemetry);
            }
            // Prepared sessions expire once idle (`--session-idle-timeout`),
            // also when nobody looks them up again.
            p.spawn_session_reaper();
            p
        }
        Err(e) => {
            tracing::error!("Failed to create proxy: {}", e);
            return Err(e.into());
        }
    };
    let proxy = std::sync::Arc::new(tokio::sync::RwLock::new(proxy));

    // Start notification socket server if configured.
    // The event sender is wrapped in Arc for sharing across request handlers.
    // Handlers extract tool_use blocks from LLM responses and broadcast them.
    let notification_event_tx: EventSender = if let Some(socket_path) = notification_socket {
        tracing::info!("Starting notification socket server at {:?}", socket_path);
        match NotificationSocketServer::bind(&socket_path).await {
            Ok(mut server) => {
                server.set_recorder_turn(recorder_turn.clone());
                // HD-AREQ6: probes of this proxy's held overload sequences.
                server.set_overload_prober(llm_api_proxy::overload_probe::OverloadProber::new(
                    proxy.read().await.overload_sequences().clone(),
                ));
                let event_tx = Arc::new(server.event_sender());
                // Spawn server task in background
                tokio::spawn(async move {
                    if let Err(e) = server.run().await {
                        tracing::error!("Notification socket server error: {}", e);
                    }
                });
                Some(event_tx)
            }
            Err(e) => {
                tracing::error!("Failed to bind notification socket: {}", e);
                return Err(e.into());
            }
        }
    } else {
        None
    };

    // Determine whether to capture all LLM requests (CLI flag or env var)
    let capture_all = capture_all_llm_requests
        || std::env::var("AH_CAPTURE_ALL_LLM_REQUESTS")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
    if capture_all {
        tracing::info!("Capture-all-LLM-requests mode enabled");
    }

    // Sub-agent tracker state, shared across request handlers.
    // Only allocated when capture-all mode is enabled.
    let sub_agent_tracker: Option<SharedSubAgentTracker> = if capture_all {
        Some(Arc::new(Mutex::new(HashMap::new())))
    } else {
        None
    };

    // Create Axum router for HTTP endpoints (same as test server)
    let proxy_for_chat = proxy.clone();
    let proxy_for_responses_stream = proxy.clone();
    let proxy_for_messages = proxy.clone();
    let proxy_for_gemini = proxy.clone();
    let proxy_for_models = proxy.clone();
    let proxy_for_models_root = proxy.clone();
    let proxy_for_model_retrieve = proxy.clone();
    let proxy_for_model_retrieve_root = proxy.clone();
    let proxy_for_chat_root = proxy.clone();
    let proxy_for_prepare_session = proxy.clone();
    let proxy_for_end_session = proxy.clone();
    let event_tx_chat = notification_event_tx.clone();
    let event_tx_chat_root = notification_event_tx.clone();
    let event_tx_messages = notification_event_tx.clone();
    let event_tx_gemini = notification_event_tx.clone();
    let capture_all_chat = capture_all;
    let capture_all_chat_root = capture_all;
    let tracker_chat_root = sub_agent_tracker.clone();
    let capture_all_responses = capture_all;
    let capture_all_messages = capture_all;
    let tracker_chat = sub_agent_tracker.clone();
    let tracker_messages = sub_agent_tracker.clone();
    let cursor_state = CursorMockState::new(proxy.clone(), notification_event_tx.clone());
    let app = add_cursor_routes(
        Router::new()
            .route(
                "/v1/chat/completions",
                post(move |headers: HeaderMap, body| {
                    handle_chat_completion(
                        proxy_for_chat.clone(),
                        headers,
                        body,
                        event_tx_chat.clone(),
                        capture_all_chat,
                        tracker_chat.clone(),
                    )
                }),
            )
            .route(
                "/v1/responses",
                openai_responses_method_router(
                    proxy.clone(),
                    notification_event_tx.clone(),
                    capture_all_responses,
                ),
            )
            // Codex strips the base_url path for the Responses WebSocket and
            // posts to the same root path when a custom HTTP-only provider is
            // configured with a host-only URL. Mirror both methods here so
            // switching transports does not turn a valid custom endpoint into
            // an HTTP 405 before the first scenario request is captured.
            .route(
                "/responses",
                openai_responses_method_router(
                    proxy.clone(),
                    notification_event_tx.clone(),
                    capture_all_responses,
                ),
            )
            .route(
                "/v1/responses/{id}/events",
                get(move |path| {
                    handle_openai_responses_stream(proxy_for_responses_stream.clone(), path)
                }),
            )
            .route(
                "/v1/messages",
                post(move |headers: HeaderMap, body| {
                    handle_anthropic_messages(
                        proxy_for_messages.clone(),
                        headers,
                        body,
                        event_tx_messages.clone(),
                        capture_all_messages,
                        tracker_messages.clone(),
                    )
                }),
            )
            .route(
                "/v1beta/models/{model_method}",
                post(move |path: Path<String>, headers: HeaderMap, body| {
                    handle_gemini_generate_content(
                        proxy_for_gemini.clone(),
                        path,
                        headers,
                        body,
                        event_tx_gemini.clone(),
                    )
                }),
            )
            .route(
                "/v1/models",
                get(move |headers: HeaderMap| {
                    handle_list_models(proxy_for_models.clone(), headers)
                }),
            )
            // The OpenAI "retrieve model" route. A client that validates its
            // configured model before starting asks for it BY ID, and the
            // listing route is not a substitute — see `handle_retrieve_model`.
            .route(
                "/v1/models/{model_id}",
                get(move |path: Path<String>, headers: HeaderMap| {
                    handle_retrieve_model(proxy_for_model_retrieve.clone(), path, headers)
                }),
            )
            // …and the same three at the ROOT, for a client configured with a
            // host-only base URL.
            //
            // The `/responses` alias above exists for exactly this reason, and
            // OpenAI-compatible clients differ on whether the `/v1` belongs to
            // the base URL or to the path they append: GitHub Copilot's BYOK
            // provider appends `/chat/completions` and `/models/{id}` to
            // whatever it is given, verbatim. Without these aliases a host-only
            // base URL 404s on every call — and Copilot reports that 404 as
            // "Model '<id>' not found on provider", which is a diagnosis of the
            // wrong thing entirely.
            .route(
                "/chat/completions",
                post(move |headers: HeaderMap, body| {
                    handle_chat_completion(
                        proxy_for_chat_root.clone(),
                        headers,
                        body,
                        event_tx_chat_root.clone(),
                        capture_all_chat_root,
                        tracker_chat_root.clone(),
                    )
                }),
            )
            .route(
                "/models",
                get(move |headers: HeaderMap| {
                    handle_list_models(proxy_for_models_root.clone(), headers)
                }),
            )
            .route(
                "/models/{model_id}",
                get(move |path: Path<String>, headers: HeaderMap| {
                    handle_retrieve_model(proxy_for_model_retrieve_root.clone(), path, headers)
                }),
            )
            .route(
                "/prepare-session",
                post(move |body| handle_prepare_session(proxy_for_prepare_session.clone(), body)),
            )
            .route(
                "/end-session",
                post(move |body| handle_end_session(proxy_for_end_session.clone(), body)),
            )
            // `/health` is served by the admin router merged below.
            .fallback(|req: axum::http::Request<axum::body::Body>| async move {
                tracing::warn!("Unhandled request path: {}", req.uri());
                (axum::http::StatusCode::NOT_FOUND, "Not Found")
            })
            .layer(CorsLayer::permissive()),
        cursor_state,
    );
    let app = add_antigravity_routes(
        app,
        proxy.clone(),
        notification_event_tx.clone(),
        antigravity_experiments_payload(&[]),
    );

    // Mount the amp RivetKit / thread-actor backend so that an amp-cli pointed
    // at AMP_URL=<this proxy> reaches its native "Approval Required" flow. The
    // amp routes live under /api/* and /actors/* (namespaced away from the
    // proxy's /v1/*, /responses, cursor, and gemini routes) and carry their own
    // state, so this is a plain merge that does not disturb the host router.
    // The marker/framelog paths are taken from the same env vars the standalone
    // POC backend uses, so the native-TUI recorder harness can drive it.
    let app = maybe_add_amp_backend(
        app,
        None,
        None,
        &[],
        request_log_path.as_deref(),
        &notification_event_tx,
    );

    // HD-AREQ2: watch the session for silence. Installed here rather than at
    // construction because the detector publishes on the notification
    // socket's channel, which only exists once the socket server is up.
    if let (Some(policy), Some(tx)) = (&proxy_silence_policy, &notification_event_tx) {
        let detector = Arc::new(llm_api_proxy::silence::SilenceDetector::new(
            *policy,
            "",
            (**tx).clone(),
        ));
        detector.spawn_watch();
        let mut guard = proxy.write().await;
        let monitors = guard.exchange_monitors().clone().with_silence(detector);
        guard.set_exchange_monitors(monitors);
    }

    // `llm_proxy_request_completed` / `llm_proxy_upstream_failed`: each
    // request is logged once its handler has chosen the client's status.
    let app = app.layer(axum::middleware::from_fn(
        llm_api_proxy::request_log::log_request_outcomes,
    ));

    // HD-AREQ5 and HD-AREQ2: observe every exchange — capture it, redacted,
    // for the session's AHR file, and watch for the session going silent.
    let monitors = proxy.read().await.exchange_monitors().clone();
    let app = match (monitors.is_empty(), notification_event_tx.clone()) {
        (false, Some(tx)) => app.layer(axum::middleware::from_fn_with_state(
            (monitors, tx),
            llm_api_proxy::traffic_capture::capture_http_exchanges,
        )),
        _ => app,
    };

    // The admin surface (`llm_api_proxy::proxy_admin`): an admin token is
    // refused on every session route above, and the admin routes (with the
    // public `/health`) are merged after that layer, outside the traffic
    // capture and CORS, so they are judged by the admin authentication alone.
    let app = app
        // Inside the client authentication: what it lets through is an
        // admitted request (`llm_api_proxy::listener_bounds`).
        .layer(axum::middleware::from_fn(
            llm_api_proxy::listener_bounds::admit_request,
        ))
        .layer(axum::middleware::from_fn_with_state(
            llm_api_proxy::client_auth::ClientGate {
                auth: client_auth.clone(),
                proxy: proxy.clone(),
            },
            llm_api_proxy::client_auth::require_client_credential,
        ))
        .layer(axum::middleware::from_fn_with_state(
            admin_auth.clone(),
            llm_api_proxy::proxy_admin::refuse_admin_tokens,
        ))
        .merge(llm_api_proxy::proxy_admin::admin_router(
            proxy.clone(),
            Arc::new(admin_auth.on_device_listener()),
        ));

    // Bind to address (judged above). Port 0 requests dynamic allocation
    // from the OS.
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let actual_port = listener.local_addr()?.port();
    if admin_auth.is_enabled() {
        llm_api_proxy::admin::warn_if_exposed(&admin_auth, "proxy", &addr);
    }
    if let Some(admin_addr) = admin_listen {
        let admin_listener = tokio::net::TcpListener::bind(admin_addr).await?;
        let bound = admin_listener.local_addr()?;
        llm_api_proxy::admin::warn_if_exposed(&admin_auth, "proxy --admin-listen", &bound);
        let admin_app = llm_api_proxy::proxy_admin::admin_router(proxy.clone(), admin_auth.clone());
        tokio::spawn(async move {
            if let Err(error) = axum::serve(admin_listener, admin_app).await {
                tracing::error!(%error, "the admin listener stopped");
            }
        });
        tracing::info!(%bound, "admin surface listening");
        #[allow(clippy::disallowed_methods)] // Machine-readable, like the port line below
        {
            println!("[llm-api-proxy] Admin listening on {bound}");
        }
    }

    tracing::info!("Server listening on {}:{}", host, actual_port);
    let bound = SocketAddr::new(bind_host, actual_port);
    llm_api_proxy::log_events::log_started("proxy", &bound, admin_auth.is_enabled());
    // Beyond loopback the proxy starts only with a client token mode
    // (`validate_listener` above), so `llm_proxy_exposed` stays a guard; a
    // token mode there sends tokens in clear over plain HTTP.
    llm_api_proxy::log_events::warn_if_exposed(
        "proxy",
        &bound,
        holds_provider_key,
        client_auth.is_required(),
    );
    llm_api_proxy::client_auth::warn_if_tokens_in_clear(client_auth_config.as_ref(), &bound);

    // Print port announcement to stdout for programmatic discovery by test harnesses.
    // This is not a log message - it's a machine-readable interface for discovering the
    // dynamically assigned port when --port 0 is used. Using println! (not tracing)
    // ensures it goes to stdout regardless of log configuration.
    #[allow(clippy::disallowed_methods)] // Legitimate CLI output, not logging
    {
        println!("[llm-api-proxy] Server listening on port {}", actual_port);
    }

    // Run the server, with each connection's peer address (a refused client
    // is logged with it, `llm_proxy_request_refused`) and within the
    // listener's bounds.
    llm_api_proxy::listener_bounds::serve(
        listener,
        app,
        llm_api_proxy::listener_bounds::ForwardingLimits::default().within_descriptor_limit(),
    )
    .await?;

    Ok(())
}

/// Run as a test server for integration testing
#[allow(clippy::too_many_arguments)] // Function mirrors CLI shape for clarity
async fn run_test_server(
    port: u16,
    host: String,
    scenario_file: PathBuf,
    agent_type: String,
    agent_version: String,
    strict_tools_validation: bool,
    backend_style: Option<String>,
    request_log_path: Option<PathBuf>,
    log_headers: bool,
    log_body: bool,
    log_responses: bool,
    minimize_logs: bool,
    scenario_defines: Vec<String>,
    scenario_vars: Option<PathBuf>,
    catalog_models: Vec<String>,
    antigravity_experiment_flags: Vec<(String, bool)>,
    notification_socket: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    tracing::info!("Starting LLM API Proxy test server on port {}", port);
    tracing::info!("Host bind address: {}", host);
    tracing::info!("Scenario file: {}", scenario_file.display());
    tracing::info!("Scenario file exists: {}", scenario_file.exists());
    tracing::info!("Agent type: {}", agent_type);
    tracing::info!("Agent version: {}", agent_version);
    tracing::info!("Strict tools validation: {}", strict_tools_validation);
    tracing::info!("Backend style: {:?}", backend_style);
    tracing::info!("Request log path: {:?}", request_log_path);
    tracing::info!("Log headers: {}", log_headers);
    tracing::info!("Log body: {}", log_body);
    tracing::info!("Log responses: {}", log_responses);

    // Set logging environment variables
    if let Some(log_path) = &request_log_path {
        std::env::set_var("REQUEST_LOG_TEMPLATE", log_path);
        tracing::info!("Set REQUEST_LOG_TEMPLATE={}", log_path.display());
    }

    // Set logging policy flags
    std::env::set_var(
        "LLM_API_PROXY_LOG_HEADERS",
        if log_headers { "true" } else { "false" },
    );
    std::env::set_var(
        "LLM_API_PROXY_LOG_BODY",
        if log_body { "true" } else { "false" },
    );
    std::env::set_var(
        "LLM_API_PROXY_LOG_RESPONSES",
        if log_responses { "true" } else { "false" },
    );

    // Create proxy configuration for scenario playback
    let mut config = ProxyConfig::default();
    config.server.host = host.clone();
    config.server.port = port;
    config.scenario.enabled = true;
    config.scenario.scenario_file = Some(scenario_file.to_string_lossy().to_string());
    config.scenario.agent_type = Some(agent_type.to_string());
    config.scenario.agent_version = Some(agent_version.to_string());
    config.scenario.strict_tools_validation = strict_tools_validation;
    config.scenario.minimize_logs = minimize_logs;
    config.scenario.backend_style = backend_style;
    config.scenario.catalog_models = catalog_models;
    if !scenario_defines.is_empty() {
        config.scenario.scenario_defines = Some(scenario_defines.clone());
    }
    config.scenario.vars_file = scenario_vars;

    // Create the proxy
    tracing::info!(
        "Creating proxy with config: agent_type={:?}, agent_version={:?}, scenario_file={:?}",
        config.scenario.agent_type,
        config.scenario.agent_version,
        config.scenario.scenario_file
    );
    let proxy = match LlmApiProxy::new(config).await {
        Ok(p) => {
            tracing::info!("Proxy created successfully");
            p
        }
        Err(e) => {
            tracing::error!("Failed to create proxy: {}", e);
            return Err(e.into());
        }
    };
    let proxy = std::sync::Arc::new(tokio::sync::RwLock::new(proxy));

    // Start notification socket server if configured.
    // When present, handlers extract tool_use blocks from LLM responses and
    // broadcast them to connected listeners (e.g., the session recorder).
    let notification_event_tx: EventSender = if let Some(socket_path) = notification_socket {
        tracing::info!("Starting notification socket server at {:?}", socket_path);
        match NotificationSocketServer::bind(&socket_path).await {
            Ok(server) => {
                let event_tx = Arc::new(server.event_sender());
                tokio::spawn(async move {
                    if let Err(e) = server.run().await {
                        tracing::error!("Notification socket server error: {}", e);
                    }
                });
                Some(event_tx)
            }
            Err(e) => {
                tracing::error!("Failed to bind notification socket: {}", e);
                return Err(e.into());
            }
        }
    } else {
        None
    };

    // Create Axum router for HTTP endpoints
    let proxy_for_chat = proxy.clone();
    let proxy_for_chat_compat = proxy.clone();
    let proxy_for_responses_stream = proxy.clone();
    let proxy_for_messages = proxy.clone();
    let proxy_for_minimax_messages = proxy.clone();
    let proxy_for_gemini = proxy.clone();
    let proxy_for_models = proxy.clone();
    let proxy_for_models_root = proxy.clone();
    let proxy_for_model_retrieve = proxy.clone();
    let proxy_for_model_retrieve_root = proxy.clone();
    let proxy_for_chat_root = proxy.clone();
    let event_tx_chat = notification_event_tx.clone();
    let event_tx_chat_compat = notification_event_tx.clone();
    let event_tx_chat_root = notification_event_tx.clone();
    let event_tx_messages = notification_event_tx.clone();
    let event_tx_minimax_messages = notification_event_tx.clone();
    let event_tx_gemini = notification_event_tx.clone();
    let cursor_state = CursorMockState::new(proxy.clone(), notification_event_tx.clone());
    let app = add_cursor_routes(
        Router::new()
            .route(
                "/v1/chat/completions",
                post(move |headers: HeaderMap, body| {
                    handle_chat_completion(
                        proxy_for_chat.clone(),
                        headers,
                        body,
                        event_tx_chat.clone(),
                        false,
                        None,
                    )
                }),
            )
            // Alibaba DashScope's OpenAI-compatible endpoint (used by qwen-code's
            // default `coding[-intl].dashscope.aliyuncs.com/compatible-mode/v1`
            // base) posts chat completions to `/compatible-mode/v1/chat/completions`
            // rather than the bare `/v1/chat/completions`. Alias it to the same
            // handler so a connect-redirected qwen agent that keeps dialing its
            // REAL provider host reaches the scripted scenario backend.
            .route(
                "/compatible-mode/v1/chat/completions",
                post(move |headers: HeaderMap, body| {
                    handle_chat_completion(
                        proxy_for_chat_compat.clone(),
                        headers,
                        body,
                        event_tx_chat_compat.clone(),
                        false,
                        None,
                    )
                }),
            )
            .route(
                "/v1/responses",
                openai_responses_method_router(proxy.clone(), notification_event_tx.clone(), false),
            )
            // Match the live proxy: host-only custom provider URLs use this
            // root path for both HTTP and WebSocket Responses transports.
            .route(
                "/responses",
                openai_responses_method_router(proxy.clone(), notification_event_tx.clone(), false),
            )
            .route(
                "/v1/responses/{id}/events",
                get(move |path| {
                    handle_openai_responses_stream(proxy_for_responses_stream.clone(), path)
                }),
            )
            // Codex's remote compaction endpoint (EP16): a provider that
            // supports remote compaction is asked to compact here (v1), and a
            // scenario's `compaction: true` role answers it. Both spellings, as
            // for `/responses`, because a host-only base URL drops the `/v1`.
            .route(
                "/v1/responses/compact",
                openai_responses_compact_router(proxy.clone(), notification_event_tx.clone()),
            )
            .route(
                "/responses/compact",
                openai_responses_compact_router(proxy.clone(), notification_event_tx.clone()),
            )
            .route(
                "/v1/messages",
                post(move |headers: HeaderMap, body| {
                    handle_anthropic_messages(
                        proxy_for_messages.clone(),
                        headers,
                        body,
                        event_tx_messages.clone(),
                        false,
                        None,
                    )
                }),
            )
            // MiniMax's Anthropic-compatible API mounts the Messages route
            // under `/anthropic` (base URL `https://api.minimax.io/anthropic`),
            // so MiniMax Code on a Token Plan key, connect-redirected to this
            // server, posts `/anthropic/v1/messages`; the capture classifies
            // that path as inference on the MiniMax hosts
            // (`mitm::is_known_llm_inference_endpoint`).
            .route(
                "/anthropic/v1/messages",
                post(move |headers: HeaderMap, body| {
                    handle_anthropic_messages(
                        proxy_for_minimax_messages.clone(),
                        headers,
                        body,
                        event_tx_minimax_messages.clone(),
                        false,
                        None,
                    )
                }),
            )
            .route(
                "/v1beta/models/{model_method}",
                post(move |path: Path<String>, headers: HeaderMap, body| {
                    handle_gemini_generate_content(
                        proxy_for_gemini.clone(),
                        path,
                        headers,
                        body,
                        event_tx_gemini.clone(),
                    )
                }),
            )
            .route(
                "/v1/models",
                get(move |headers: HeaderMap| {
                    handle_list_models(proxy_for_models.clone(), headers)
                }),
            )
            // The OpenAI "retrieve model" route, plus the root-relative aliases
            // a client with a host-only base URL composes. See the identical
            // block in the live-proxy router above for why both exist.
            .route(
                "/v1/models/{model_id}",
                get(move |path: Path<String>, headers: HeaderMap| {
                    handle_retrieve_model(proxy_for_model_retrieve.clone(), path, headers)
                }),
            )
            .route(
                "/chat/completions",
                post(move |headers: HeaderMap, body| {
                    handle_chat_completion(
                        proxy_for_chat_root.clone(),
                        headers,
                        body,
                        event_tx_chat_root.clone(),
                        false,
                        None,
                    )
                }),
            )
            .route(
                "/models",
                get(move |headers: HeaderMap| {
                    handle_list_models(proxy_for_models_root.clone(), headers)
                }),
            )
            .route(
                "/models/{model_id}",
                get(move |path: Path<String>, headers: HeaderMap| {
                    handle_retrieve_model(proxy_for_model_retrieve_root.clone(), path, headers)
                }),
            )
            .route("/health", axum::routing::get(|| async { "OK" }))
            .fallback(|req: axum::http::Request<axum::body::Body>| async move {
                tracing::warn!("Unhandled request path: {}", req.uri());
                (axum::http::StatusCode::NOT_FOUND, "Not Found")
            })
            .layer(CorsLayer::permissive()),
        cursor_state,
    );
    let app = add_antigravity_routes(
        app,
        proxy.clone(),
        notification_event_tx.clone(),
        antigravity_experiments_payload(&antigravity_experiment_flags),
    );
    let app = add_muse_routes(app, proxy.clone());

    // Mount the amp RivetKit / thread-actor backend so that an amp-cli pointed
    // at AMP_URL=<this proxy> reaches its native "Approval Required" flow. The
    // amp routes live under /api/* and /actors/* (namespaced away from the
    // proxy's /v1/*, /responses, cursor, and gemini routes) and carry their own
    // state, so this is a plain merge that does not disturb the host router.
    // The marker/framelog paths are taken from the same env vars the standalone
    // POC backend uses, so the native-TUI recorder harness can drive it.
    let app = maybe_add_amp_backend(
        app,
        Some(scenario_file.as_path()),
        Some(agent_type.as_str()),
        &scenario_defines,
        request_log_path.as_deref(),
        &notification_event_tx,
    );
    let app = app.layer(axum::middleware::from_fn(
        llm_api_proxy::request_log::log_request_outcomes,
    ));

    // Bind to address. Port 0 requests dynamic allocation from the OS.
    let bind_host: IpAddr = host.parse::<IpAddr>().map_err(|e| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid host '{}': {}", host, e),
        )
    })?;
    let addr = SocketAddr::new(bind_host, port);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let actual_port = listener.local_addr()?.port();

    tracing::info!("Server listening on {}:{}", host, actual_port);

    // Print port announcement to stdout for programmatic discovery by test harnesses.
    // This is not a log message - it's a machine-readable interface for discovering the
    // dynamically assigned port when --port 0 is used. Using println! (not tracing)
    // ensures it goes to stdout regardless of log configuration.
    #[allow(clippy::disallowed_methods)] // Legitimate CLI output, not logging
    {
        println!("[llm-api-proxy] Server listening on port {}", actual_port);
    }

    // Run the server
    axum::serve(listener, app).await?;

    Ok(())
}

/// Convert ProxyResponse to appropriate Axum response type
fn proxy_response_to_axum_response(response: ProxyResponse) -> Response {
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;

    // Check if this is an SSE response
    if let Some(sse_data) = response.sse_data {
        use axum::body::Body;
        use axum::http::header;

        let mut headers = HeaderMap::new();
        for (key, value) in &response.headers {
            if let Ok(header_name) = header::HeaderName::from_bytes(key.as_bytes()) {
                if let Ok(header_value) = header::HeaderValue::from_str(value) {
                    headers.insert(header_name, header_value);
                }
            }
        }

        // Use an async streaming body with small delays between chunks.
        // This produces chunked transfer-encoding and ensures SSE events
        // are delivered incrementally rather than in a single TCP packet.
        // Some OpenAI SDK clients (e.g., Node.js undici/fetch used by
        // Copilot CLI) fail to parse SSE when the entire body arrives at
        // once, even with chunked encoding.
        let chunks: Vec<String> =
            sse_data.split_inclusive("\n\n").map(|chunk| chunk.to_owned()).collect();
        let (mut tx, rx) = futures::channel::mpsc::channel::<Result<String, std::io::Error>>(32);
        tokio::spawn(async move {
            use futures::SinkExt;
            for chunk in chunks {
                if tx.send(Ok(chunk)).await.is_err() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        });
        let body = Body::from_stream(rx);

        let mut builder = Response::builder()
            .status(StatusCode::from_u16(response.status).unwrap_or(StatusCode::OK))
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-cache")
            .header(header::CONNECTION, "keep-alive");
        // Agent Harbor's own markers (`x-agent-harbor-synthesized` on a
        // synthesized turn) travel with the stream; other captured headers keep
        // the stream-specific set above.
        for (name, value) in &headers {
            if name.as_str().starts_with("x-agent-harbor-") {
                builder = builder.header(name, value);
            }
        }
        return builder.body(body).unwrap();
    }

    // Regular JSON response. Honor the ProxyResponse's status and headers
    // (the SSE branch above already does); without this the JSON branch
    // silently dropped both — so an error response with status=429 and
    // `retry-after: <seconds>` reached the wire as a plain 200 with
    // application/json and no header, defeating the proxy's
    // overload-retry path downstream.
    use axum::http::header;
    let mut builder = Response::builder()
        .status(StatusCode::from_u16(response.status).unwrap_or(StatusCode::OK))
        .header(header::CONTENT_TYPE, "application/json");
    for (key, value) in &response.headers {
        if let Ok(name) = header::HeaderName::from_bytes(key.as_bytes()) {
            if let Ok(val) = header::HeaderValue::from_str(value) {
                builder = builder.header(name, val);
            }
        }
    }
    let body = serde_json::to_vec(&response.payload).unwrap_or_default();
    builder
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| axum::response::Json(response.payload).into_response())
}

fn is_openai_chat_session_title_request(body: &serde_json::Value) -> bool {
    let Some(messages) = body.get("messages").and_then(|messages| messages.as_array()) else {
        return false;
    };

    messages.iter().any(|message| {
        message
            .get("content")
            .and_then(|content| content.as_str())
            .is_some_and(|content| {
                content.contains("Reply with only a description in four words or less")
                    || content.contains("provide a concise description of this session")
            })
    })
}

fn synthetic_openai_chat_text_response(
    content: &str,
    streaming: bool,
    requested_model: Option<&str>,
) -> ProxyResponse {
    let selected_model = requested_model
        .filter(|model| !model.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("openai"));
    let id = format!("chatcmpl-{}", uuid::Uuid::new_v4());
    let created = chrono::Utc::now().timestamp();

    if streaming {
        let escaped = serde_json::to_string(content).unwrap_or_else(|_| "\"Session\"".to_string());
        let model = serde_json::to_string(&selected_model).expect("string serialization");
        let sse_data = format!(
            "data: {{\"id\":\"{id}\",\"object\":\"chat.completion.chunk\",\"created\":{created},\"model\":{model},\"choices\":[{{\"index\":0,\"delta\":{{\"content\":{escaped}}},\"finish_reason\":null}}]}}\n\n\
data: {{\"id\":\"{id}\",\"object\":\"chat.completion.chunk\",\"created\":{created},\"model\":{model},\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":0,\"completion_tokens\":1,\"total_tokens\":1}}}}\n\n\
data: [DONE]\n\n"
        );
        return ProxyResponse {
            status: 200,
            payload: serde_json::Value::Null,
            headers: HashMap::from([
                ("content-type".to_string(), "text/event-stream".to_string()),
                ("cache-control".to_string(), "no-cache".to_string()),
            ]),
            sse_data: Some(sse_data),
            serving_credential_account: None,
            provider_original: None,
            spend_signals: Vec::new(),
            rate_limit_absorbed: None,
            overload_delivery: None,
        };
    }

    ProxyResponse {
        status: 200,
        payload: serde_json::json!({
            "id": id,
            "object": "chat.completion",
            "created": created,
            "model": selected_model,
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": content,
                },
                "finish_reason": "stop",
            }],
            "usage": {
                "prompt_tokens": 0,
                "completion_tokens": 1,
                "total_tokens": 1,
            },
        }),
        headers: HashMap::new(),
        sse_data: None,
        serving_credential_account: None,
        provider_original: None,
        spend_signals: Vec::new(),
        rate_limit_absorbed: None,
        overload_delivery: None,
    }
}

/// Mount the amp RivetKit / thread-actor protocol backend onto the proxy router.
///
/// Reuses the shared `amp_poc_backend::amp_proto` server core (the exact code
/// the standalone `amp-poc-backend` POC serves) so an amp-cli pointed at
/// `AMP_URL=<proxy>` reaches its native "Approval Required" flow: HTTP bootstrap
/// (`/api/internal`, `/api/thread-actors`, `/actors/metadata`), the BARE-framed
/// userActor engine WS, and the thread-actor JSON-RPC WS that drives the
/// tool_lease → approval → executor_tool_result round-trip.
///
/// Marker/framelog paths come from the same env vars the POC binary reads
/// (`AMP_POC_MARKER`, `AMP_POC_FRAMELOG`), so the native-TUI recorder harness
/// can point real amp at the proxy and observe the leased tool land its marker.
///
/// In scenario mode (`run_test_server` with `agent_type == "amp"`) the backend
/// is additionally handed the scenario's scripted tool sequence — mapped to
/// amp's native executor tools (`create_file`/`edit_file`/`Bash`) and resolved
/// against `workspace_root` — plus a broadcast hook so each served tool is
/// mirrored onto the proxy's notification socket for the proxy → AHR tool-event
/// bridge (the same bridge cursor/gemini/qwen/copilot use). amp speaks its own
/// RivetKit protocol (server-side inference), so this is the ONLY source of
/// amp's tool activity for the AHR agreement.
fn maybe_add_amp_backend(
    app: Router,
    scenario_file: Option<&std::path::Path>,
    agent_type: Option<&str>,
    scenario_defines: &[String],
    request_log: Option<&std::path::Path>,
    event_tx: &EventSender,
) -> Router {
    // Only build the scripted tool sequence when this run is actually driving
    // amp; other agents may still have the (inert) amp routes mounted.
    let scenario_tools = if agent_type == Some("amp") {
        scenario_file
            .map(|path| build_amp_scenario_tools(path, scenario_defines))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    // Roles, when the scenario declares them. A role knows which prompt it
    // answers and what the assistant SAYS, which the flat tool list above does
    // not — an amp run against a role-less scenario answered every prompt with
    // the fixed string "Done.", which is a mocked AGENT rather than a mocked
    // provider.
    let scenario_roles = if agent_type == Some("amp") {
        scenario_file
            .map(|path| build_amp_scenario_roles(path, scenario_defines))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let config = amp_poc_backend::amp_proto::AmpProtoConfig {
        marker: std::env::var_os("AMP_POC_MARKER").map(PathBuf::from),
        framelog: std::env::var_os("AMP_POC_FRAMELOG").map(PathBuf::from),
        scenario_tools: scenario_tools.clone(),
        scenario_roles: scenario_roles.clone(),
        // The root a workspace-relative tool path resolves against, applied
        // after the prompt's captures are substituted — see
        // `AmpProtoConfig::workspace_root`.
        workspace_root: scenario_defines
            .iter()
            .find_map(|define| define.strip_prefix("workspace_root=").map(PathBuf::from)),
    };
    let mut state = amp_poc_backend::amp_proto::AmpState::new(config);

    // The scenario language has one definition, in this crate; amp reaches it
    // through this callback rather than depending on it.
    let resolver: amp_poc_backend::amp_proto::PromptResolver =
        Arc::new(|text: &str, prompt: &str| {
            llm_api_proxy::scenario::resolve_prompt_between_in(text, &[prompt.to_string()])
                .map_err(|e| e.to_string())
        });
    state = state.with_prompt_resolver(resolver);

    // …and the same for role matching, so `${match:…}` — the pattern that lets
    // ONE role definition answer a dynamic sibling set — means the same thing
    // for amp as for every other agent. amp is the one agent whose role routing
    // is not the scenario player's, because it never sends an LLM request the
    // player could answer, so without this it would silently be the only agent
    // that could not run a fan-out scenario.
    let matcher: amp_poc_backend::amp_proto::PromptMatcher =
        Arc::new(|literals: &[String], prompt: &str| {
            if literals.is_empty() {
                return Some(Vec::new());
            }
            ah_scenario_format::PromptMatch::All(literals.to_vec())
                .captures_in(prompt)
                .map(|captures| captures.into_iter().collect())
        });
    state = state.with_prompt_matcher(matcher);

    // Route amp's registered tool schema through the ONE request-capture
    // mechanism: instead of amp writing its own `{"type":"request",...}` line,
    // it fires a hook and the proxy records a `CapturedRequest` (wire = amp)
    // into the same consolidated sink chat requests use. The capture pipeline
    // then canonicalizes amp's tools into agent-requests/amp/<version>/tools.json.
    if let Some(log_path) = request_log {
        let recorder = llm_api_proxy::request_recorder::RequestRecorder::new(Some(
            log_path.to_string_lossy().to_string(),
        ));
        let hook: amp_poc_backend::amp_proto::ToolsRegisterHook =
            Arc::new(move |tools: &serde_json::Value| {
                let tool_array = tools.as_array().cloned().unwrap_or_default();
                let captured = llm_api_proxy::request_recorder::CapturedRequest::new(
                    "amp",
                    "",
                    llm_api_proxy::request_recorder::WireProtocol::Amp,
                    tool_array,
                    serde_json::json!({ "tools": tools }),
                    "",
                );
                if let Err(error) = recorder.record(&captured) {
                    tracing::warn!(error = %error, "failed to record amp tool schema");
                }
            });
        state = state.with_tools_register_hook(hook);

        // …and each PROMPT amp sends, in the same log, in the shape the
        // conversation-opening reader expects. This is what makes an amp case's
        // prompt trace non-empty: amp never sends an LLM request, so its thread
        // message is the only record of what the loop actually said to it.
        let prompt_recorder = llm_api_proxy::request_recorder::RequestRecorder::new(Some(
            log_path.to_string_lossy().to_string(),
        ));
        let prompt_hook: amp_poc_backend::amp_proto::PromptHook = Arc::new(move |prompt: &str| {
            let mut captured = llm_api_proxy::request_recorder::CapturedRequest::new(
                "amp",
                "",
                llm_api_proxy::request_recorder::WireProtocol::Amp,
                Vec::new(),
                serde_json::json!({
                    "messages": [{
                        "role": "user",
                        "content": [{ "type": "text", "text": prompt }]
                    }]
                }),
                "",
            );
            captured.extra.insert(
                "path".to_string(),
                serde_json::Value::String("/api/thread-actors/append-user-msg".to_string()),
            );
            if let Err(error) = prompt_recorder.record(&captured) {
                tracing::warn!(error = %error, "failed to record amp prompt");
            }
        });
        state = state.with_prompt_hook(prompt_hook);
    }

    // Attach the proxy → AHR broadcast hook mirroring cursor's
    // broadcast_cursor_expected_event: each served scenario tool becomes an
    // ExpectedEvent on the notification socket, which the REST executor's
    // proxy-tool-event bridge accumulates and flushes into the AHR as ToolUse.
    if let Some(tx) = event_tx.clone() {
        let hook: amp_poc_backend::amp_proto::ToolEventHook = Arc::new(move |index, tool| {
            let event = ah_core::expected_events::ExpectedEvent::new(
                tool.tool_call_id.clone(),
                index,
                tool.tool_name.clone(),
                tool.args.clone(),
                ah_core::expected_events::ApiFormat::Anthropic,
            );
            let event_data = ExpectedEventData::from_expected_event(&event, "amp");
            if let Err(error) =
                llm_api_proxy::notification_socket::send_expected_event(&tx, event_data)
            {
                tracing::warn!("Failed to broadcast amp expected event: {:?}", error);
            } else {
                tracing::info!(
                    "Broadcasted amp expected event: tool={}, id={}, index={}",
                    tool.tool_name,
                    tool.tool_call_id,
                    index
                );
            }
        });
        state = state.with_tool_event_hook(hook);
    }

    tracing::info!(
        thread_id = state.thread_id(),
        scenario_tools = scenario_tools.len(),
        scenario_roles = scenario_roles.len(),
        "amp protocol backend mounted (/api/*, /actors/*)"
    );
    amp_poc_backend::amp_proto::merge_amp_routes(app, state)
}

/// Parse a scenario's ROLES into the turns amp plays.
///
/// One turn per `llmResponse` the role owns: the tools the timeline scripted
/// before it (`agentEdits`, `agentToolUse`) mapped into amp's native executor
/// vocabulary, then the assistant text that response carries. That is the same
/// grouping the LLM-dialect path uses — a model turn is "these tool calls, then
/// this answer" — expressed in the only vocabulary amp has, because amp runs its
/// inference server-side and never sends a request a provider mock could answer.
///
/// `${prompt_between:…}` placeholders are left INTACT here and resolved at lease
/// time against the live prompt (see `PromptResolver`): the paths they name are
/// chosen by the caller at run time and are not knowable from the file.
fn build_amp_scenario_roles(
    scenario_file: &std::path::Path,
    scenario_defines: &[String],
) -> Vec<amp_poc_backend::amp_proto::AmpScenarioRole> {
    use ah_scenario_format::{ContentBlock, ResponseElement, TimelineEvent, ToolUseData};
    use amp_poc_backend::amp_proto::{AmpScenarioRole, AmpScenarioTurn};
    use llm_api_proxy::scenario::tool_profiles::ToolProfiles;

    let workspace_root = scenario_defines
        .iter()
        .find_map(|d| d.strip_prefix("workspace_root=").map(PathBuf::from))
        .or_else(|| std::env::current_dir().ok());

    let scenario = match ah_scenario_format::Scenario::from_file(scenario_file) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(
                "amp backend: failed to parse scenario {}: {e}",
                scenario_file.display()
            );
            return Vec::new();
        }
    };

    let Some(role_configs) = scenario.server.as_ref().and_then(|s| s.roles.as_ref()) else {
        // Role-less pure-text scenarios (no tool calls, e.g. screen-parity
        // markdown rendering scenarios) synthesize one default role from the
        // untagged `llmResponse` turns so Amp renders the scripted assistant
        // text instead of falling back to the tool-only default.
        let has_tools = scenario.timeline.iter().any(|t| {
            matches!(
                &t.event,
                TimelineEvent::AgentToolUse { .. } | TimelineEvent::AgentEdits { .. }
            ) || matches!(
                &t.event,
                TimelineEvent::LlmResponse { llm_response, .. }
                    if llm_response.iter().any(|el| matches!(
                        el,
                        ResponseElement::AgentToolUse { .. } | ResponseElement::AgentEdits { .. }
                    ))
            )
        });
        if has_tools {
            return Vec::new();
        }
        let mut turns = Vec::new();
        for tagged in &scenario.timeline {
            if let TimelineEvent::LlmResponse { llm_response, .. } = &tagged.event {
                let mut text = String::new();
                for element in llm_response {
                    if let ResponseElement::Assistant { assistant } = element {
                        for step in assistant {
                            if let ContentBlock::Text(chunk) = &step.content {
                                if !text.is_empty() && !text.ends_with('\n') {
                                    text.push('\n');
                                }
                                text.push_str(chunk);
                            }
                        }
                    }
                }
                if !text.is_empty() {
                    turns.push(AmpScenarioTurn {
                        tools: Vec::new(),
                        text,
                    });
                }
            }
        }
        if turns.is_empty() {
            return Vec::new();
        }
        return vec![AmpScenarioRole {
            name: "default".to_string(),
            prompt_contains: Vec::new(),
            prompt_excludes: Vec::new(),
            turns,
        }];
    };

    let profiles = match &workspace_root {
        Some(root) => ToolProfiles::with_workspace_root(root.clone()),
        None => ToolProfiles::new(),
    };
    let map_tool = |tool: &ToolUseData| {
        map_amp_tool(
            &profiles,
            &tool.tool_name,
            &tool.args,
            tool.tool_call_id.as_deref(),
            workspace_root.as_deref(),
        )
    };

    let mut roles: Vec<AmpScenarioRole> = Vec::new();
    for (name, config) in role_configs {
        let mut role = AmpScenarioRole {
            name: name.clone(),
            prompt_contains: config
                .prompt_contains
                .as_ref()
                .map(|m| m.literals().to_vec())
                .unwrap_or_default(),
            prompt_excludes: config
                .prompt_excludes
                .as_ref()
                .map(|m| m.literals().to_vec())
                .unwrap_or_default(),
            turns: Vec::new(),
        };

        let mut pending: Vec<amp_poc_backend::amp_proto::AmpScenarioTool> = Vec::new();
        for tagged in &scenario.timeline {
            if tagged.role.as_deref() != Some(name.as_str()) {
                continue;
            }
            match &tagged.event {
                TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                    pending.extend(map_tool(agent_tool_use));
                }
                TimelineEvent::AgentEdits { agent_edits, .. } => {
                    pending.extend(amp_edit_tools(
                        &profiles,
                        agent_edits,
                        workspace_root.as_deref(),
                    ));
                }
                TimelineEvent::LlmResponse { llm_response, .. } => {
                    // Empty responses are tool-round separators for the
                    // dialect-driven scenarios (for example, a read result
                    // followed by a write). AMP receives one complete native
                    // turn per connection, so ending the turn here would
                    // finalize the session before the queued write is served.
                    // Keep the pending tools together until the next visible
                    // response instead.
                    if llm_response.is_empty() {
                        continue;
                    }
                    let mut text = String::new();
                    for element in llm_response {
                        match element {
                            ResponseElement::Assistant { assistant } => {
                                for step in assistant {
                                    if let ContentBlock::Text(chunk) = &step.content {
                                        if !text.is_empty() {
                                            text.push('\n');
                                        }
                                        text.push_str(chunk);
                                    }
                                }
                            }
                            ResponseElement::AgentToolUse { agent_tool_use } => {
                                pending.extend(map_tool(agent_tool_use));
                            }
                            ResponseElement::AgentEdits { agent_edits } => {
                                pending.extend(amp_edit_tools(
                                    &profiles,
                                    agent_edits,
                                    workspace_root.as_deref(),
                                ));
                            }
                            _ => {}
                        }
                    }
                    role.turns.push(AmpScenarioTurn {
                        tools: std::mem::take(&mut pending),
                        text,
                    });
                }
                _ => {}
            }
        }
        // Tools with no closing response still form a turn — the loop reads the
        // FILE, and dropping them would leave it reading a missing one.
        if !pending.is_empty() {
            role.turns.push(AmpScenarioTurn {
                tools: pending,
                text: String::new(),
            });
        }
        if !role.turns.is_empty() {
            roles.push(role);
        }
    }

    tracing::info!(
        "amp backend: built {} role(s) from {}",
        roles.len(),
        scenario_file.display()
    );
    roles
}

/// Map one canonical scenario tool onto amp's native executor tool.
fn map_amp_tool(
    profiles: &llm_api_proxy::scenario::tool_profiles::ToolProfiles,
    tool_name: &str,
    args: &std::collections::HashMap<String, serde_yaml::Value>,
    tool_call_id: Option<&str>,
    workspace_root: Option<&std::path::Path>,
) -> Option<amp_poc_backend::amp_proto::AmpScenarioTool> {
    use llm_api_proxy::scenario::tool_profiles::AgentSoftware;

    let call = profiles.map_tool_call_with_id(AgentSoftware::Amp, tool_name, args, tool_call_id)?;
    let mut args_map = serde_json::Map::new();
    for (k, v) in &call.args {
        let mut jv = serde_json::to_value(v).unwrap_or(serde_json::Value::Null);
        if k == "path" {
            // amp's create_file/edit_file/Read reject relative paths.
            //
            // A path that still carries a `${…}` capture is left alone: its
            // VALUE is not known until the prompt arrives, and it is routinely
            // an absolute path the loop named. Joining the placeholder text
            // under the workspace produced `<workspace>/C:/Users/…/review-1.json`
            // once the capture was substituted into it, which amp then failed to
            // `mkdir`. Those are made absolute after resolution instead, by
            // `amp_proto`'s `absolutize_tool_path`.
            if let Some(s) = jv.as_str() {
                let p = std::path::Path::new(s);
                if p.is_relative() && !s.contains("${") {
                    if let Some(root) = workspace_root {
                        jv = serde_json::Value::String(root.join(p).to_string_lossy().to_string());
                    }
                }
            }
        }
        args_map.insert(k.clone(), jv);
    }
    Some(amp_poc_backend::amp_proto::AmpScenarioTool {
        tool_name: call.name,
        tool_call_id: tool_call_id.map(str::to_string).unwrap_or_else(|| call.id.clone()),
        args: serde_json::Value::Object(args_map),
    })
}

/// The amp tool calls that carry out an `agentEdits` step.
///
/// The loop-mode scenarios express every file the agent writes as `agentEdits`
/// rather than as an explicit `agentToolUse`, because that is the form every
/// other agent's dialect is generated from. Amp has no dialect, so the same
/// declaration is turned into `create_file` leases its real executor runs.
fn amp_edit_tools(
    profiles: &llm_api_proxy::scenario::tool_profiles::ToolProfiles,
    edits: &ah_scenario_format::AgentEditsData,
    workspace_root: Option<&std::path::Path>,
) -> Vec<amp_poc_backend::amp_proto::AmpScenarioTool> {
    use ah_scenario_format::AgentEditsData;

    let files: Vec<(String, String)> = match edits {
        AgentEditsData::Extended(ext) => ext
            .files
            .iter()
            .map(|spec| (spec.path.clone(), spec.content.clone().unwrap_or_default()))
            .collect(),
        // The simple form declares only a path and a line count — no content —
        // so there is nothing for amp to write. Skipped rather than leased as an
        // empty file: an empty file at the path the loop reads is worse than no
        // file, because it passes an existence check and fails a content one.
        AgentEditsData::Simple(_) => Vec::new(),
    };

    files
        .into_iter()
        .filter_map(|(path, content)| {
            let mut args = std::collections::HashMap::new();
            args.insert("path".to_string(), serde_yaml::Value::String(path));
            args.insert("content".to_string(), serde_yaml::Value::String(content));
            map_amp_tool(profiles, "writeFile", &args, None, workspace_root)
        })
        .collect()
}

/// Parse a scenario file's ordered `agentToolUse` steps and map each to amp's
/// native executor tool call (via [`ToolProfiles`] for `AgentSoftware::Amp`),
/// resolving relative file `path` args to absolute paths under `workspace_root`
/// (amp's create_file/edit_file/Read reject relative paths).
fn build_amp_scenario_tools(
    scenario_file: &std::path::Path,
    scenario_defines: &[String],
) -> Vec<amp_poc_backend::amp_proto::AmpScenarioTool> {
    use llm_api_proxy::scenario::tool_profiles::{AgentSoftware, ToolProfiles};

    let workspace_root = scenario_defines
        .iter()
        .find_map(|d| d.strip_prefix("workspace_root=").map(PathBuf::from))
        .or_else(|| std::env::current_dir().ok());

    let scenario = match ah_scenario_format::Scenario::from_file(scenario_file) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(
                "amp backend: failed to parse scenario {}: {e}",
                scenario_file.display()
            );
            return Vec::new();
        }
    };

    let profiles = match &workspace_root {
        Some(root) => ToolProfiles::with_workspace_root(root.clone()),
        None => ToolProfiles::new(),
    };

    let mut tools = Vec::new();
    let mut collect = |tool: &ah_scenario_format::ToolUseData| {
        let Some(call) = profiles.map_tool_call_with_id(
            AgentSoftware::Amp,
            &tool.tool_name,
            &tool.args,
            tool.tool_call_id.as_deref(),
        ) else {
            tracing::warn!(
                "amp backend: no amp mapping for scenario tool {}",
                tool.tool_name
            );
            return;
        };
        // Convert mapped args (yaml) to json, making file `path` absolute.
        let mut args_map = serde_json::Map::new();
        for (k, v) in &call.args {
            let mut jv = serde_json::to_value(v).unwrap_or(serde_json::Value::Null);
            if k == "path" {
                if let Some(s) = jv.as_str() {
                    let p = std::path::Path::new(s);
                    if p.is_relative() {
                        if let Some(root) = &workspace_root {
                            jv = serde_json::Value::String(
                                root.join(p).to_string_lossy().to_string(),
                            );
                        }
                    }
                }
            }
            args_map.insert(k.clone(), jv);
        }
        tools.push(amp_poc_backend::amp_proto::AmpScenarioTool {
            tool_name: call.name,
            tool_call_id: tool.tool_call_id.clone().unwrap_or_else(|| call.id.clone()),
            args: serde_json::Value::Object(args_map),
        });
    };

    for tagged in &scenario.timeline {
        match &tagged.event {
            ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                collect(agent_tool_use);
            }
            ah_scenario_format::TimelineEvent::LlmResponse { llm_response, .. } => {
                for element in llm_response {
                    if let ah_scenario_format::ResponseElement::AgentToolUse { agent_tool_use } =
                        element
                    {
                        collect(agent_tool_use);
                    }
                }
            }
            _ => {}
        }
    }
    tracing::info!(
        "amp backend: built {} scripted tool(s) from {}",
        tools.len(),
        scenario_file.display()
    );
    tools
}

fn antigravity_model(model: &str, display_name: &str) -> serde_json::Value {
    serde_json::json!({
        "model": model,
        "displayName": display_name,
        "maxTokens": 1_048_576,
        "maxOutputTokens": 65_536,
        "tokenizerType": "LLAMA_WITH_SPECIAL",
        "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
        "modelProvider": "MODEL_PROVIDER_GOOGLE",
        "recommended": true,
    })
}

/// Model catalog required by agy's bootstrap, planner, and intent classifier.
/// The auxiliary model IDs are looked up even when the requested/default model
/// is the deterministic Agent Harbor fixture model.
fn antigravity_available_models_payload() -> serde_json::Value {
    serde_json::json!({
        "models": {
            "agent-harbor-test": antigravity_model(
                "MODEL_PLACEHOLDER_M500",
                "Agent Harbor Test",
            ),
            // agy 1.1.10 resolves this internal model enum while constructing
            // the executor, even when a different selectable model is active.
            "agent-harbor-test-executor": antigravity_model(
                "MODEL_PLACEHOLDER_M50",
                "Agent Harbor Test Executor",
            ),
            // The same release resolves a separate checkpoint model while
            // constructing slash-command and workspace checkpoint support.
            "agent-harbor-test-checkpoint": antigravity_model(
                "MODEL_PLACEHOLDER_M36",
                "Agent Harbor Test Checkpoint",
            ),
            (ah_domain_types::model_defaults::identifiers::GEMINI_2_5_FLASH_LITE): antigravity_model(
                "MODEL_GOOGLE_GEMINI_2_5_FLASH_LITE",
                "Gemini 2.5 Flash Lite",
            ),
            (ah_domain_types::model_defaults::identifiers::GEMINI_2_5_FLASH): antigravity_model(
                "MODEL_GOOGLE_GEMINI_2_5_FLASH",
                "Gemini 2.5 Flash",
            ),
            (ah_domain_types::model_defaults::identifiers::GEMINI_2_5_PRO): antigravity_model(
                "MODEL_GOOGLE_GEMINI_2_5_PRO",
                "Gemini 2.5 Pro",
            ),
        },
        "defaultAgentModelId": "agent-harbor-test",
        "agentModelSorts": [{
            "displayName": "Agent",
            "groups": [{
                "displayName": "Models",
                "modelIds": ["agent-harbor-test"],
            }],
        }],
        "commandModelIds": ["agent-harbor-test"],
    })
}

async fn handle_antigravity_load_code_assist() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "currentTier": {
            "id": "standard-tier",
            "name": "Gemini Code Assist",
            "userDefinedCloudaicompanionProject": false,
            "privacyNotice": {},
            "usesGcpTos": true,
        },
        "allowedTiers": [{
            "id": "standard-tier",
            "name": "Gemini Code Assist",
        }],
        "cloudaicompanionProject": "agent-harbor-test",
    }))
}

async fn handle_antigravity_available_models() -> axum::Json<serde_json::Value> {
    axum::Json(antigravity_available_models_payload())
}

async fn handle_antigravity_quota() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({ "buckets": [] }))
}

/// The experiment flags the stand-in's `listExperiments` answer gives
/// Antigravity CLI (`--agent-type agy`): the smallest set under which agy
/// loads its rules and instruction files.
///
/// Against Google's servers (2026-12-12, agy 1.5.18, the operator's own
/// sign-in, SAC-M8's real-login run) `listExperiments` answered 101
/// experiment ids and 784 flags, among them `enable-customization-kind-rule`
/// (and `-agent`, `-skill`, `-hooks`, `-mcp`, `-plugin`, `-workflow`) set
/// `true`, and agy sent the workspace's `AGENTS.md` and its rules in the
/// system instruction's `<user_rules>` section. Answered
/// `{"experimentIds": []}`, agy 1.5.18 and 1.5.5 send neither (2026-12-09,
/// `issues/2026-12-09-antigravity-cli-omits-a-delivered-rule-when-run-against-a-stand-in-provider.org`).
/// Measured against this stand-in on arch on 2026-12-12 with agy 1.5.18
/// (the SAC-M8 matrix's Antigravity row): the full 784-flag answer, and
/// `enable-customization-kind-rule = true` alone, each bring back both the
/// rule (`~/.gemini/config/rules/<name>.md` in the managed home) and
/// `AGENTS.md`; the empty answer leaves both out. No other flag was needed,
/// so no other is sent: an unrequested flag could change what agy does in
/// every other test that drives it against the stand-in.
const ANTIGRAVITY_EXPERIMENT_FLAGS: &[(&str, bool)] = &[("enable-customization-kind-rule", true)];

/// The stand-in's `listExperiments` answer, in the shape Google's answer
/// has: `experimentIds` and `flags`, each flag a `name` with a `boolValue`.
/// The flags are [`ANTIGRAVITY_EXPERIMENT_FLAGS`], each replaced by the
/// `overrides` entry of the same name, then the `overrides` no default
/// names, in their order (test-server `--antigravity-experiment-flag`).
fn antigravity_experiments_payload(overrides: &[(String, bool)]) -> serde_json::Value {
    let mut flags: Vec<(String, bool)> = ANTIGRAVITY_EXPERIMENT_FLAGS
        .iter()
        .map(|(name, value)| (name.to_string(), *value))
        .collect();
    for (name, value) in overrides {
        match flags.iter_mut().find(|(known, _)| known == name) {
            Some(flag) => flag.1 = *value,
            None => flags.push((name.clone(), *value)),
        }
    }
    let flags: Vec<serde_json::Value> = flags
        .iter()
        .map(|(name, value)| serde_json::json!({ "name": name, "boolValue": value }))
        .collect();
    serde_json::json!({ "experimentIds": [], "flags": flags })
}

/// One `--antigravity-experiment-flag` value: `NAME=true` or `NAME=false`.
fn parse_antigravity_experiment_flag(value: &str) -> Result<(String, bool), String> {
    let (name, flag) =
        value.split_once('=').ok_or_else(|| format!("{value:?} is not NAME=BOOL"))?;
    let name = name.trim();
    if name.is_empty() {
        return Err(format!("{value:?} names no flag"));
    }
    let flag = match flag.trim() {
        "true" => true,
        "false" => false,
        other => return Err(format!("{other:?} is not true or false")),
    };
    Ok((name.to_string(), flag))
}

async fn handle_antigravity_empty() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({}))
}

async fn handle_antigravity_userinfo() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "id": "agent-harbor-test",
        "email": "agent-harbor@example.invalid",
        "verified_email": true,
    }))
}

async fn handle_antigravity_token() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "access_token": "agent-harbor-test-access-token",
        "expires_in": 3600,
        "token_type": "Bearer",
    }))
}

fn antigravity_unleash_features_payload() -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "features": [],
    })
}

async fn handle_antigravity_unleash_features() -> axum::Json<serde_json::Value> {
    axum::Json(antigravity_unleash_features_payload())
}

async fn handle_antigravity_unleash_ack() -> axum::http::StatusCode {
    axum::http::StatusCode::ACCEPTED
}

/// Antigravity CLI's Google endpoints. `experiments` is the
/// `listExperiments` answer ([`antigravity_experiments_payload`]).
fn add_antigravity_routes(
    app: Router,
    proxy: Arc<tokio::sync::RwLock<LlmApiProxy>>,
    event_tx: EventSender,
    experiments: serde_json::Value,
) -> Router {
    app.route(
        "/v1internal:loadCodeAssist",
        post(handle_antigravity_load_code_assist),
    )
    .route(
        "/v1internal:retrieveUserQuotaSummary",
        post(handle_antigravity_quota),
    )
    .route(
        "/v1internal:fetchAvailableModels",
        post(handle_antigravity_available_models),
    )
    .route("/v1internal:fetchUserInfo", post(handle_antigravity_empty))
    .route(
        "/v1internal:fetchAdminControls",
        post(handle_antigravity_empty),
    )
    .route(
        "/v1internal:setUserSettings",
        post(handle_antigravity_empty),
    )
    .route(
        "/v1internal:listExperiments",
        post(move || {
            let experiments = experiments.clone();
            async move { axum::Json(experiments) }
        }),
    )
    .route(
        "/v1internal:writeTrajectoryAcls",
        post(handle_antigravity_empty),
    )
    .route(
        "/v1internal:recordCodeAssistMetrics",
        post(handle_antigravity_empty),
    )
    .route(
        "/v1internal:streamGenerateContent",
        post(move |headers: HeaderMap, body| {
            handle_antigravity_stream_generate_content(
                proxy.clone(),
                headers,
                body,
                event_tx.clone(),
            )
        }),
    )
    // Auth hosts remain forward-only in production. Hermetic tests explicitly
    // route them to this backend so fixture credentials cannot reach Google.
    .route("/token", post(handle_antigravity_token))
    .route("/oauth2/v2/userinfo", get(handle_antigravity_userinfo))
    .route(
        "/api/client/features",
        get(handle_antigravity_unleash_features),
    )
    .route("/api/client/register", post(handle_antigravity_unleash_ack))
    .route("/api/client/metrics", post(handle_antigravity_unleash_ack))
}

fn add_cursor_routes(app: Router, state: CursorMockState) -> Router {
    let run_state = state.clone();
    let run_unary_state = state.clone();
    let append_state = state;

    app.route(
        "/aiserver.v1.DashboardService/GetMe",
        post(handle_cursor_get_me),
    )
    .route(
        "/aiserver.v1.DashboardService/GetUserPrivacyMode",
        post(handle_cursor_empty_proto),
    )
    .route(
        "/aiserver.v1.ServerConfigService/GetServerConfig",
        post(handle_cursor_empty_proto),
    )
    .route(
        "/aiserver.v1.DashboardService/GetTeamAdminSettingsOrEmptyIfNotInTeam",
        post(handle_cursor_empty_proto),
    )
    .route(
        "/aiserver.v1.DashboardService/GetTeamReposOrEmptyIfNotInTeam",
        post(handle_cursor_empty_proto),
    )
    .route(
        "/aiserver.v1.DashboardService/GetCliDownloadUrl",
        post(handle_cursor_empty_proto),
    )
    // Interactive native-TUI composer bootstrap: after the workspace-trust check
    // clears, cursor-agent's TUI (NOT the ACP path) POSTs these three Connect-RPC
    // Unary calls while mounting the composer. Without routes the mock 404s them
    // (verified first-hand by decoding the request-capture `captures.ndjson`:
    // GetManagedSkills/GetGlobalCommands/NameAgent returned 404 while GetMe/
    // BootstrapStatsig/GetServerConfig etc. were 200). An empty 200 protobuf is a
    // valid Connect Unary response for each (empty managed-skills list, empty
    // global-commands list, empty agent name → cursor keeps its default name),
    // mirroring the other empty-proto dashboard routes. The ACP path never calls
    // these, which is why only the native-TUI path needs them. (Note: adding these
    // eliminates the 404s but does NOT by itself complete the round-trip — the
    // native-TUI RunSSE turn has a separate, deeper blocker; see the RA-Cursor
    // native-TUI e2e for the tracked residual.)
    .route(
        "/aiserver.v1.DashboardService/GetManagedSkills",
        post(handle_cursor_empty_proto),
    )
    .route(
        "/aiserver.v1.DashboardService/GetGlobalCommands",
        post(handle_cursor_empty_proto),
    )
    .route(
        "/aiserver.v1.AiService/NameAgent",
        post(handle_cursor_empty_proto),
    )
    .route(
        "/aiserver.v1.AiService/GetUsableModels",
        post(handle_cursor_get_usable_models),
    )
    .route(
        "/aiserver.v1.AiService/GetDefaultModelForCli",
        post(handle_cursor_get_default_model),
    )
    // ACP-mode bootstrap analytics: `cursor-agent acp`'s `initSharedServices()`
    // POSTs `BootstrapStatsig` (twice) before GetMe. Serve empty 200 protobuf so
    // the session-services init does not abort (verified first-hand: without this
    // it routed upstream and 401'd, failing `session/new`).
    // Interactive cursor-agent (native TUI) POSTs `/auth/exchange_user_api_key`
    // with `Authorization: Bearer <token>` to exchange its API key for a session
    // token BEFORE it opens the RunSSE turn stream. Without a route the mock 404s,
    // cursor's auth exchange returns null, and cursor drops into a "Connection
    // lost. Retry attempted." loop and never reaches RunSSE (verified first-hand by
    // decoding the request-capture MITM's captures.ndjson: GetMe/BootstrapStatsig
    // 200 but exchange_user_api_key 404). The ACP path never calls this (it uses
    // file-credentials directly), which is why only the native-TUI path needs it.
    // cursor accepts any 200 JSON carrying BOTH `accessToken` and `refreshToken`
    // (verified from the cursor-cli 2026.04.08 bundle:
    // `"accessToken" in n && "refreshToken" in n ? n : null`).
    .route(
        "/auth/exchange_user_api_key",
        post(handle_cursor_exchange_user_api_key),
    )
    .route(
        "/aiserver.v1.AnalyticsService/BootstrapStatsig",
        post(handle_cursor_analytics_json),
    )
    .route(
        "/aiserver.v1.AnalyticsService/TrackEvents",
        post(handle_cursor_analytics_json),
    )
    .route(
        "/aiserver.v1.AnalyticsService/SubmitLogs",
        post(handle_cursor_analytics_json),
    )
    .route(
        "/agent.v1.AgentService/RunSSE",
        post(move |headers: HeaderMap, body: Bytes| {
            handle_cursor_run_sse(run_state.clone(), headers, body)
        }),
    )
    .route(
        "/agent.v1.AgentService/Run",
        post(move |headers: HeaderMap, body: Bytes| {
            handle_cursor_run_sse(run_unary_state.clone(), headers, body)
        }),
    )
    .route(
        "/aiserver.v1.BidiService/BidiAppend",
        post(move |body: Bytes| handle_cursor_bidi_append(append_state.clone(), body)),
    )
}

/// Muse Code's non-inference routes on the scenario test server.
///
/// Muse derives these from the same base URL as inference: with
/// `--base-url http://127.0.0.1:<port>/v1` (or `-c endpoint_transport.base_url=…`
/// under `serve`) it drops the `/v1` and requests `<origin>/muse-code/…`
/// (specs/3rd-Party-Agents/Muse.md, "API endpoints"). Inference itself is the
/// shared `/v1/responses` route: the capture showed a standard Responses
/// request and stream, so the existing converter serves it unchanged.
///
/// - `GET /muse-code/models` — the catalog, built from the scenario's models
///   (fatal in `exec` when missing or malformed).
/// - `GET /muse-code/config` — remote feature configuration. Muse 1.4.8 did
///   not request it in any offline `exec` or `serve` run (M2), so the stub's
///   `{}` is unverified against the binary; it exists so that a build that
///   does fetch it is answered here, and logged, rather than falling through
///   to a 404.
/// - `POST /muse-code/telemetry/{traces,logs}` — OTLP/HTTP export, accepted
///   and dropped with the empty success body the OTLP specification defines
///   (<https://opentelemetry.io/docs/specs/otlp/#otlphttp-response>). Not
///   requested offline either, with or without `TBH_DISABLE_TELEMETRY=1`.
fn add_muse_routes(app: Router, proxy: Arc<tokio::sync::RwLock<LlmApiProxy>>) -> Router {
    app.route(
        "/muse-code/models",
        get(move || handle_muse_model_catalog(proxy.clone())),
    )
    .route("/muse-code/config", get(handle_muse_remote_config))
    .route("/muse-code/telemetry/{signal}", post(handle_muse_telemetry))
}

async fn handle_muse_model_catalog(
    proxy: Arc<tokio::sync::RwLock<LlmApiProxy>>,
) -> axum::Json<serde_json::Value> {
    let models = proxy.read().await.first_scenario_models().await;
    tracing::info!(?models, "Serving the Muse model catalog");
    axum::Json(llm_api_proxy::scenario::muse_model_catalog(&models))
}

async fn handle_muse_remote_config() -> axum::Json<serde_json::Value> {
    tracing::info!("Serving the Muse remote config stub");
    axum::Json(serde_json::json!({}))
}

async fn handle_muse_telemetry(Path(signal): Path<String>) -> axum::Json<serde_json::Value> {
    tracing::info!(%signal, "Dropping Muse telemetry export");
    axum::Json(serde_json::json!({}))
}

async fn handle_cursor_empty_proto() -> Response {
    cursor_proto_response(Vec::new())
}

async fn handle_cursor_get_me() -> Response {
    cursor_proto_response(llm_api_proxy::cursor_proto::encode_cursor_get_me_response())
}

async fn handle_cursor_get_usable_models() -> Response {
    cursor_proto_response(llm_api_proxy::cursor_proto::encode_cursor_model_list(
        &ah_domain_types::model_defaults::provider_model("cursor"),
    ))
}

async fn handle_cursor_get_default_model() -> Response {
    cursor_proto_response(llm_api_proxy::cursor_proto::encode_cursor_default_model(
        &ah_domain_types::model_defaults::provider_model("cursor"),
    ))
}

async fn handle_cursor_analytics_json() -> Response {
    axum::response::Json(serde_json::json!({})).into_response()
}

/// Mock `/auth/exchange_user_api_key`: exchange the presented API key/bearer token
/// for a session token pair. cursor's interactive native-TUI launch calls this
/// before RunSSE and only accepts a 200 JSON body carrying BOTH `accessToken` and
/// `refreshToken` (else it treats auth as failed and never opens the turn stream).
/// The token values are opaque to the mock — the RunSSE/BidiAppend backend is what
/// serves the scripted turn — so echo a deterministic session token pair.
async fn handle_cursor_exchange_user_api_key() -> Response {
    // Return JWT-FORMAT tokens (header.payload.signature, exp far in the future).
    // Cursor validates the exchanged accessToken as a JWT and reads its `exp`; a
    // non-JWT opaque string fails that check so cursor refuses to cache it and
    // re-exchanges on every authenticated request (~37x/turn, every ~2.3s). A
    // well-formed long-lived JWT lets cursor cache the session token and stop the
    // re-auth churn. The signature is not verified by the mock backend.
    const ACCESS_TOKEN: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJhaC1tb2NrLWN1cnNvci11c2VyIiwiaXNzIjoiaHR0cHM6Ly9hcGkyLmN1cnNvci5zaCIsImF1ZCI6ImN1cnNvciIsInNjb3BlIjoiY3Vyc29yIiwiZXhwIjo0MTAyNDQ0ODAwLCJpYXQiOjE3MDAwMDAwMDB9.YWgtbW9jay1zaWduYXR1cmUtbm90LXZlcmlmaWVk";
    axum::response::Json(serde_json::json!({
        "accessToken": ACCESS_TOKEN,
        "refreshToken": ACCESS_TOKEN,
    }))
    .into_response()
}

async fn handle_cursor_bidi_append(state: CursorMockState, body: Bytes) -> Response {
    match llm_api_proxy::cursor_proto::parse_bidi_append_request_body(&body) {
        Ok(append) => {
            match append.message {
                llm_api_proxy::cursor_proto::CursorClientMessage::RunRequest { prompt } => {
                    // The conversation state first: the prompt is what wakes the
                    // RunSSE driver, which then reads it.
                    let turn_ids =
                        llm_api_proxy::cursor_proto::parse_bidi_append_conversation_turn_ids(&body)
                            .unwrap_or_default();
                    state.set_conversation_turn_ids(&append.request_id, turn_ids).await;
                    state.set_prompt(&append.request_id, prompt).await;
                }
                llm_api_proxy::cursor_proto::CursorClientMessage::WriteResult(result) => {
                    state.record_write_result(&append.request_id, result).await;
                }
                llm_api_proxy::cursor_proto::CursorClientMessage::KvResult(result) => {
                    state.record_kv_result(result).await;
                }
                llm_api_proxy::cursor_proto::CursorClientMessage::Heartbeat
                | llm_api_proxy::cursor_proto::CursorClientMessage::Other => {}
            }
            cursor_proto_response(Vec::new())
        }
        Err(error) => {
            tracing::warn!("Failed to parse Cursor BidiAppend request: {}", error);
            cursor_proto_response(Vec::new())
        }
    }
}

async fn handle_cursor_run_sse(
    state: CursorMockState,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let request_id = llm_api_proxy::cursor_proto::parse_bidi_request_id_body(&body)
        .unwrap_or_else(|| format!("cursor-{}", uuid::Uuid::new_v4()));
    tracing::info!("Received Cursor RunSSE request: {}", request_id);

    let request_headers = extract_session_headers_for_proxy(&headers);
    // Refused before the stream opens, so no round is routed.
    if let Some(refusal) = ended_session_refusal(&state.proxy, &request_headers).await {
        return refusal;
    }
    let (mut tx, rx) = futures::channel::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(32);
    let stream_state = state.clone();
    let stream_request_id = request_id.clone();
    // Every round runs in the stream's own task: it carries the session that
    // admitted the turn, if one did.
    let admitted_session = llm_api_proxy::proxy::admitted_session();
    tokio::spawn(async move {
        use futures::SinkExt;

        if let Err(error) = llm_api_proxy::proxy::with_admitted_session(
            admitted_session,
            drive_cursor_run_sse(
                stream_state,
                stream_request_id.clone(),
                request_headers,
                &mut tx,
            ),
        )
        .await
        {
            tracing::error!(
                request_id = %stream_request_id,
                "Cursor RunSSE stream failed: {}",
                error
            );
        }

        let _ = tx.send(Ok(llm_api_proxy::cursor_proto::encode_connect_end_stream())).await;
    });

    cursor_connect_stream_response(rx)
}

/// A single Cursor tool invocation resolved from a scenario tool call: either the
/// in-process `write_file` tool or the self-exec'd `shell` tool. Both flow through
/// the SAME `ExecServerMessage`/`ExecClientMessage` exchange and bookkeeping; the
/// only differences are the server-frame encoding (`write_args` vs `shell_args`),
/// whether a filesystem path is asserted, and the synthesized tool-result text.
enum CursorToolDispatch {
    Write(llm_api_proxy::cursor_proto::CursorWriteCommand),
    Shell(llm_api_proxy::cursor_proto::CursorShellCommand),
}

impl CursorToolDispatch {
    fn from_tool_call(tool_call: &serde_json::Value, exec_id: u32) -> Option<Self> {
        if let Some(command) =
            llm_api_proxy::cursor_proto::cursor_write_from_openai_tool_call(tool_call, exec_id)
        {
            return Some(Self::Write(command));
        }
        llm_api_proxy::cursor_proto::cursor_shell_from_openai_tool_call(tool_call, exec_id)
            .map(Self::Shell)
    }

    /// A `CursorWriteCommand`-shaped record used only for pending-tool tracking and
    /// expected-event broadcasting (both keyed by `exec_id`). For the shell arm the
    /// `path` field is empty and `tool_name` is `shell`.
    fn bookkeeping(&self) -> llm_api_proxy::cursor_proto::CursorWriteCommand {
        match self {
            Self::Write(command) => command.clone(),
            Self::Shell(command) => llm_api_proxy::cursor_proto::CursorWriteCommand {
                exec_id: command.exec_id,
                tool_call_id: command.tool_call_id.clone(),
                tool_name: "shell".to_string(),
                path: String::new(),
                file_text: String::new(),
                expected_args: command.expected_args.clone(),
            },
        }
    }

    fn encode_server_frame(&self) -> Vec<u8> {
        match self {
            Self::Write(command) => {
                llm_api_proxy::cursor_proto::encode_agent_write_command(command)
            }
            Self::Shell(command) => {
                llm_api_proxy::cursor_proto::encode_agent_shell_command(command)
            }
        }
    }

    fn encode_completed_frame(&self) -> Vec<u8> {
        match self {
            Self::Write(command) => {
                llm_api_proxy::cursor_proto::encode_agent_write_tool_completed(command)
            }
            Self::Shell(command) => {
                llm_api_proxy::cursor_proto::encode_agent_shell_tool_completed(command)
            }
        }
    }

    fn tool_result_content(&self) -> String {
        match self {
            Self::Write(command) => format!("Created {}", command.path),
            Self::Shell(_) => "Command completed".to_string(),
        }
    }

    fn kind_label(&self) -> &'static str {
        match self {
            Self::Write(_) => "write",
            Self::Shell(_) => "shell",
        }
    }
}

async fn drive_cursor_run_sse(
    state: CursorMockState,
    request_id: String,
    request_headers: HashMap<String, String>,
    tx: &mut CursorFrameSender,
) -> Result<(), String> {
    let prompt = resolve_cursor_initial_prompt(&state, &request_id, Duration::from_secs(5)).await;

    // A resumed conversation arrives as the turn blob ids of the run request's
    // `conversation_state`; the turns themselves live in cursor-agent's own
    // store, so read them back over KV and replay them ahead of the new prompt,
    // as the model request of a continued conversation carries them.
    let prior_turn_ids = state.conversation_turn_ids(&request_id).await;
    let mut messages = cursor_conversation_history(&state, tx, &prior_turn_ids).await?;
    messages.push(serde_json::json!({
        "role": "user",
        "content": prompt.clone(),
    }));
    let initial_payload = serde_json::json!({
        "model": ah_domain_types::model_defaults::provider_model("openai"),
        "messages": messages,
    });

    let mut response =
        match cursor_proxy_openai_request(&state, request_headers.clone(), initial_payload).await {
            Ok(response) => response,
            Err(error) => return Err(format!("Cursor scenario error: {error}")),
        };

    let mut exec_id = 1u32;
    // The assistant text of the whole turn, recorded in its checkpoint.
    let mut assistant_texts: Vec<String> = Vec::new();

    for _turn in 0..16 {
        let (assistant_text, tool_calls) = openai_response_message_parts(&response.payload);
        if !assistant_text.is_empty() {
            send_cursor_message(
                tx,
                llm_api_proxy::cursor_proto::encode_agent_text_delta(&assistant_text),
            )
            .await?;
            assistant_texts.push(assistant_text);
        }

        if tool_calls.is_empty() {
            return finish_cursor_turn(
                &state,
                tx,
                &request_id,
                &prompt,
                &assistant_texts.join("\n"),
                &prior_turn_ids,
            )
            .await;
        }

        let mut advanced_after_tool = false;
        for tool_call in tool_calls {
            // A scenario tool call maps either to Cursor's in-process `write_file`
            // tool (`write_args`) or to its `shell` tool (`shell_args`). The shell
            // arm is what lets the native launch route the effect to the remote FS:
            // the real cursor-agent self-execs the command, so the command-trace
            // shim rewrites that exec to the remote command-exec daemon.
            let dispatch = CursorToolDispatch::from_tool_call(&tool_call, exec_id);
            let Some(dispatch) = dispatch else {
                tracing::warn!("Cursor mock cannot translate tool call: {}", tool_call);
                continue;
            };

            // Session-monotonic index (survives cursor's per-turn RunSSE
            // reconnects) so the proxy → AHR bridge preserves serve order.
            let event_index =
                state.event_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let bookkeeping = dispatch.bookkeeping();
            state.insert_pending_tool(&request_id, &bookkeeping, event_index).await;
            broadcast_cursor_expected_event(
                &request_id,
                &bookkeeping,
                event_index,
                &state.event_tx,
            );
            send_cursor_message(tx, dispatch.encode_server_frame()).await?;

            // Cursor's FULL interactive Ink render loop under the recorder PTY takes
            // tens of seconds (observed ~45-48s from RunSSE to the on-screen "Run this
            // command?" dialog) before the user (here: the recorder auto-answer pipe)
            // can approve and the SAME cursor self-execs the gated shell command and
            // posts its result back over BidiAppend. A tight 30s wait here would close
            // the RunSSE stream WHILE the pipe is still working toward the answer — the
            // stream-end aborts cursor's in-flight turn/exec so the marker never lands
            // (the intermittent "Timed out waiting for Cursor tool result id=1" +
            // "RunSSE stream failed" mode). Give the result a generous window that
            // comfortably exceeds cursor's slow interactive render+approve+exec path
            // yet stays well inside the nextest per-cell budget (anti-runaway).
            let Some(result) = state
                .wait_for_write_result(&request_id, bookkeeping.exec_id, Duration::from_secs(150))
                .await
            else {
                return Err(format!(
                    "Timed out waiting for Cursor tool result id={}",
                    bookkeeping.exec_id
                ));
            };

            let result_path = result.status.success_path().unwrap_or("");
            let path_ok = match &dispatch {
                CursorToolDispatch::Write(command) => {
                    llm_api_proxy::cursor_proto::cursor_paths_match(&command.path, result_path)
                }
                // The shell tool has no path to match; a successful exit is enough.
                CursorToolDispatch::Shell(_) => true,
            };
            if !result.status.is_success() || !path_ok {
                return Err(format!(
                    "Cursor tool result did not complete: id={} kind={} expected_path={} actual={} status={:?}",
                    bookkeeping.exec_id,
                    dispatch.kind_label(),
                    bookkeeping.path,
                    result_path,
                    result.status
                ));
            }
            state.remove_pending_tool(&request_id, bookkeeping.exec_id).await;
            send_cursor_message(tx, dispatch.encode_completed_frame()).await?;

            let tool_result_payload = serde_json::json!({
                "model": ah_domain_types::model_defaults::provider_model("openai"),
                "messages": [{
                    "role": "tool",
                    "tool_call_id": bookkeeping.tool_call_id,
                    "content": dispatch.tool_result_content(),
                }],
            });
            response = match cursor_proxy_openai_request(
                &state,
                request_headers.clone(),
                tool_result_payload,
            )
            .await
            {
                Ok(response) => response,
                Err(error) => {
                    return Err(format!("Cursor tool-result scenario error: {error}"));
                }
            };
            advanced_after_tool = true;
            exec_id += 1;
        }

        if !advanced_after_tool {
            return finish_cursor_turn(
                &state,
                tx,
                &request_id,
                &prompt,
                &assistant_texts.join("\n"),
                &prior_turn_ids,
            )
            .await;
        }
    }

    Err("Cursor mock exceeded maximum scenario turns".to_string())
}

/// How long the mock waits for cursor-agent to answer one KV request.
const CURSOR_KV_TIMEOUT: Duration = Duration::from_secs(10);

/// End a Cursor turn the way Cursor's service does: store the turn's blobs in
/// cursor-agent's chat store (`KvServerMessage.set_blob_args`), send the
/// conversation checkpoint that lists every turn so far
/// (`conversation_checkpoint_update`), then `turn_ended`. The checkpoint goes
/// before `turn_ended` because cursor-agent marks a checkpoint that follows
/// `turn_ended` as `ineligible_terminal_turn`.
///
/// The turn records the user prompt and the assistant text only; tool steps
/// are not recorded. When cursor-agent does not store a blob (an error, or no
/// answer within [`CURSOR_KV_TIMEOUT`]), the turn still ends, without a
/// checkpoint, and the conversation is not resumable.
async fn finish_cursor_turn(
    state: &CursorMockState,
    tx: &mut CursorFrameSender,
    request_id: &str,
    prompt: &str,
    assistant_text: &str,
    prior_turn_ids: &[Vec<u8>],
) -> Result<(), String> {
    match store_cursor_turn(state, tx, request_id, prompt, assistant_text).await {
        Ok(turn_id) => {
            let mut turn_ids = prior_turn_ids.to_vec();
            turn_ids.push(turn_id);
            send_cursor_message(
                tx,
                llm_api_proxy::cursor_proto::encode_conversation_checkpoint(&turn_ids),
            )
            .await?;
        }
        Err(error) => {
            tracing::warn!(
                request_id,
                "Cursor mock serves no conversation checkpoint for this turn: {error}"
            );
        }
    }
    send_cursor_message(tx, llm_api_proxy::cursor_proto::encode_agent_turn_ended()).await
}

/// Store one turn's blobs in cursor-agent's chat store; returns the turn's
/// blob id.
async fn store_cursor_turn(
    state: &CursorMockState,
    tx: &mut CursorFrameSender,
    request_id: &str,
    prompt: &str,
    assistant_text: &str,
) -> Result<Vec<u8>, String> {
    let message_id = uuid::Uuid::new_v4().to_string();
    let turn = llm_api_proxy::cursor_proto::encode_agent_turn_blobs(
        prompt,
        &message_id,
        assistant_text,
        request_id,
    );
    for (blob_id, data) in &turn.blobs {
        let id = state.next_kv_id();
        send_cursor_message(
            tx,
            llm_api_proxy::cursor_proto::encode_kv_set_blob(id, blob_id, data),
        )
        .await?;
        match state.wait_for_kv_result(id, CURSOR_KV_TIMEOUT).await {
            Some(llm_api_proxy::cursor_proto::CursorKvResult {
                outcome: llm_api_proxy::cursor_proto::CursorKvOutcome::SetBlob { error: None },
                ..
            }) => {}
            Some(other) => return Err(format!("set_blob {id} was answered with {other:?}")),
            None => {
                return Err(format!(
                    "set_blob {id} got no answer in {CURSOR_KV_TIMEOUT:?}"
                ));
            }
        }
    }
    Ok(turn.turn_id)
}

/// The OpenAI-shape messages of the turns `turn_ids` names, read from
/// cursor-agent's chat store over KV: each agent turn's user message, then its
/// assistant text. A shell turn has no model message and is skipped. Fails
/// when cursor-agent cannot produce a blob the conversation names: a resumed
/// conversation whose history is missing must not be answered as a new one.
async fn cursor_conversation_history(
    state: &CursorMockState,
    tx: &mut CursorFrameSender,
    turn_ids: &[Vec<u8>],
) -> Result<Vec<serde_json::Value>, String> {
    let mut messages = Vec::new();
    for turn_id in turn_ids {
        let turn = fetch_cursor_blob(state, tx, turn_id).await?;
        let Some(refs) = llm_api_proxy::cursor_proto::parse_conversation_turn_structure(&turn)
        else {
            continue;
        };
        let user_message = fetch_cursor_blob(state, tx, &refs.user_message).await?;
        if let Some(text) = llm_api_proxy::cursor_proto::parse_user_message_text(&user_message) {
            messages.push(serde_json::json!({ "role": "user", "content": text }));
        }
        let mut assistant_texts = Vec::new();
        for step_id in &refs.steps {
            let step = fetch_cursor_blob(state, tx, step_id).await?;
            if let Some(text) =
                llm_api_proxy::cursor_proto::parse_conversation_step_assistant_text(&step)
            {
                assistant_texts.push(text);
            }
        }
        if !assistant_texts.is_empty() {
            messages.push(serde_json::json!({
                "role": "assistant",
                "content": assistant_texts.join("\n"),
            }));
        }
    }
    Ok(messages)
}

/// Read the blob `blob_id` from cursor-agent's chat store
/// (`KvServerMessage.get_blob_args`), checking that it is the blob the id
/// names (Cursor's blob ids are the SHA-256 of the bytes).
async fn fetch_cursor_blob(
    state: &CursorMockState,
    tx: &mut CursorFrameSender,
    blob_id: &[u8],
) -> Result<Vec<u8>, String> {
    let id = state.next_kv_id();
    send_cursor_message(
        tx,
        llm_api_proxy::cursor_proto::encode_kv_get_blob(id, blob_id),
    )
    .await?;
    let hex_id = hex::encode(blob_id);
    match state.wait_for_kv_result(id, CURSOR_KV_TIMEOUT).await {
        Some(llm_api_proxy::cursor_proto::CursorKvResult {
            outcome:
                llm_api_proxy::cursor_proto::CursorKvOutcome::GetBlob {
                    data: Some(data),
                    error: None,
                },
            ..
        }) => {
            if llm_api_proxy::cursor_proto::cursor_blob_id(&data) != blob_id {
                return Err(format!(
                    "cursor-agent's blob {hex_id} does not hash to its id"
                ));
            }
            Ok(data)
        }
        Some(other) => Err(format!(
            "cursor-agent did not produce conversation blob {hex_id}: {other:?}"
        )),
        None => Err(format!(
            "cursor-agent did not answer get_blob for {hex_id} in {CURSOR_KV_TIMEOUT:?}"
        )),
    }
}

async fn resolve_cursor_initial_prompt(
    state: &CursorMockState,
    request_id: &str,
    prompt_wait_timeout: Duration,
) -> String {
    match state.wait_for_prompt(request_id, prompt_wait_timeout).await {
        Some(prompt) => prompt,
        None => {
            let proxy = state.proxy.read().await;
            proxy
                .first_scenario_initial_prompt()
                .await
                .unwrap_or_else(|| "continue".to_string())
        }
    }
}

async fn send_cursor_message(tx: &mut CursorFrameSender, payload: Vec<u8>) -> Result<(), String> {
    use futures::SinkExt;

    tx.send(Ok(llm_api_proxy::cursor_proto::encode_connect_frame(
        0x00, &payload,
    )))
    .await
    .map_err(|_| "Cursor client closed RunSSE stream".to_string())
}

async fn cursor_proxy_openai_request(
    state: &CursorMockState,
    headers: HashMap<String, String>,
    payload: serde_json::Value,
) -> llm_api_proxy::Result<ProxyResponse> {
    let proxy_guard = state.proxy.read().await;
    let mode = if proxy_guard.is_scenario_mode() {
        llm_api_proxy::proxy::ProxyMode::Scenario
    } else {
        llm_api_proxy::proxy::ProxyMode::Live
    };
    let message_count = payload
        .get("messages")
        .and_then(|messages| messages.as_array())
        .map(|messages| messages.len() as u32)
        .unwrap_or(0);
    let request_id = format!("cursor-{}", uuid::Uuid::new_v4());

    let response = proxy_guard
        .proxy_request(llm_api_proxy::proxy::ProxyRequest {
            client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
            mode,
            payload,
            headers,
            request_id: request_id.clone(),
            streaming: false,
        })
        .await?;
    if let Some(tx) = &state.event_tx {
        llm_api_proxy::spend_gate::send_signals(tx, &response.spend_signals);
        broadcast_llm_api_call_openai(
            response.provider_payload(),
            &request_id,
            message_count,
            response.serving_credential_account.as_deref(),
            tx,
        );
    }
    Ok(response)
}

fn openai_response_message_parts(payload: &serde_json::Value) -> (String, Vec<serde_json::Value>) {
    let Some(message) = payload
        .get("choices")
        .and_then(|choices| choices.as_array())
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
    else {
        return (String::new(), Vec::new());
    };

    let assistant_text = match message.get("content") {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(|text| text.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    let tool_calls = message
        .get("tool_calls")
        .and_then(|tool_calls| tool_calls.as_array())
        .cloned()
        .unwrap_or_default();

    (assistant_text, tool_calls)
}

fn broadcast_cursor_expected_event(
    session_id: &str,
    command: &llm_api_proxy::cursor_proto::CursorWriteCommand,
    event_index: usize,
    event_tx: &EventSender,
) {
    let Some(tx) = event_tx else {
        return;
    };
    let event = ah_core::expected_events::ExpectedEvent::new(
        command.tool_call_id.clone(),
        event_index,
        command.tool_name.clone(),
        command.expected_args.clone(),
        ah_core::expected_events::ApiFormat::Cursor,
    );
    let event_data = ExpectedEventData::from_expected_event(&event, session_id);
    if let Err(error) = llm_api_proxy::notification_socket::send_expected_event(tx, event_data) {
        tracing::warn!("Failed to broadcast Cursor expected event: {:?}", error);
    } else {
        tracing::debug!(
            "Broadcasted Cursor expected event: tool={}, id={}, session={}",
            event.tool_name,
            event.id,
            session_id
        );
    }
}

fn maybe_broadcast_cursor_tool_result(
    session_id: &str,
    pending: &PendingCursorTool,
    result: &llm_api_proxy::cursor_proto::CursorWriteResult,
    event_tx: &EventSender,
) {
    let Some(tx) = event_tx else {
        return;
    };
    let Some(result_path) = result.status.success_path() else {
        tracing::debug!(
            "Ignoring non-success Cursor write result for id={}: {:?}",
            pending.tool_call_id,
            result.status
        );
        return;
    };
    if !llm_api_proxy::cursor_proto::cursor_paths_match(&pending.path, result_path) {
        tracing::warn!(
            "Ignoring Cursor write result with mismatched path: id={} expected={} actual={}",
            pending.tool_call_id,
            pending.path,
            result_path
        );
        return;
    }

    let event = ah_core::expected_events::ExpectedEvent::new(
        pending.tool_call_id.clone(),
        pending.event_index,
        pending.tool_name.clone(),
        pending.args.clone(),
        ah_core::expected_events::ApiFormat::Cursor,
    );
    let event_data = ExpectedEventData::from_expected_event(&event, session_id);
    if let Err(error) = llm_api_proxy::notification_socket::send_tool_result_event(tx, event_data) {
        tracing::warn!("Failed to broadcast Cursor tool-result event: {:?}", error);
    } else {
        tracing::debug!(
            "Broadcasted Cursor tool-result event: tool={}, id={}, session={}",
            event.tool_name,
            event.id,
            session_id
        );
    }
}

fn cursor_proto_response(bytes: Vec<u8>) -> Response {
    use axum::http::header;
    Response::builder()
        .status(axum::http::StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/proto")
        .body(Body::from(bytes))
        .unwrap()
}

fn cursor_connect_stream_response(
    rx: futures::channel::mpsc::Receiver<Result<Vec<u8>, std::io::Error>>,
) -> Response {
    use axum::http::header;

    Response::builder()
        .status(axum::http::StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/connect+proto")
        .header("connect-protocol-version", "1")
        .body(Body::from_stream(rx))
        .unwrap()
}

/// The agent's request headers, for a route that relays the agent's own
/// request over HTTP (Messages, Chat Completions, Responses): see
/// [`llm_api_proxy::proxy::request_headers_for_proxy`], which the client
/// authentication reads the session key from too.
fn extract_headers_for_proxy(headers: &HeaderMap) -> std::collections::HashMap<String, String> {
    llm_api_proxy::proxy::request_headers_for_proxy(headers)
}

/// The few request headers a route that **translates** the agent's request
/// into another format reads (Gemini's `generateContent`, Cursor's run
/// stream): the session key, `user-agent`, `anthropic-version` and the
/// conversation identity. The request the proxy sends there is not the
/// agent's, so the agent's other headers do not describe it. The Responses
/// WebSocket route reads only these too: its headers are the handshake's,
/// and the proxy sends each turn as an HTTP request, which the handshake's
/// headers (Codex's `OpenAI-Beta: responses_websockets=…`) do not describe.
fn extract_session_headers_for_proxy(
    headers: &HeaderMap,
) -> std::collections::HashMap<String, String> {
    let mut result = std::collections::HashMap::new();

    // Extract headers that are relevant for session lookup and authentication,
    // and the harness conversation-identity headers the monitor bootstrap
    // tells a session's own conversation by (Agent Notification Channel M9;
    // `ah_domain_types::monitor_bootstrap::CONVERSATION_IDENTITY_HEADERS`).
    let relevant_headers = [
        "authorization",
        "api-key",
        "x-api-key",
        "x-goog-api-key",
        "anthropic-version",
        "user-agent",
    ]
    .into_iter()
    .chain(
        ah_domain_types::monitor_bootstrap::CONVERSATION_IDENTITY_HEADERS
            .iter()
            .copied(),
    );

    for header_name in relevant_headers {
        if let Some(value) = headers.get(header_name) {
            if let Ok(value_str) = value.to_str() {
                result.insert(header_name.to_string(), value_str.to_string());
            }
        }
    }

    result
}

fn normalize_gemini_headers(headers: &mut std::collections::HashMap<String, String>) {
    if let Some(api_key) = headers.get("x-goog-api-key").cloned() {
        headers.entry("x-api-key".to_string()).or_insert(api_key);
    }
}

fn gemini_parts_text(parts: &[serde_json::Value]) -> String {
    parts
        .iter()
        .filter_map(|part| part.get("text").and_then(|text| text.as_str()))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn gemini_generate_content_to_openai_chat(
    body: &serde_json::Value,
    model: &str,
) -> serde_json::Value {
    let mut messages = Vec::<serde_json::Value>::new();

    if let Some(parts) = body
        .get("systemInstruction")
        .and_then(|instruction| instruction.get("parts"))
        .and_then(|parts| parts.as_array())
    {
        let system_text = gemini_parts_text(parts);
        if !system_text.is_empty() {
            messages.push(serde_json::json!({
                "role": "system",
                "content": system_text,
            }));
        }
    }

    if let Some(contents) = body.get("contents").and_then(|contents| contents.as_array()) {
        for content in contents {
            let role = content.get("role").and_then(|role| role.as_str()).unwrap_or("user");
            let Some(parts) = content.get("parts").and_then(|parts| parts.as_array()) else {
                continue;
            };

            let text = gemini_parts_text(parts);
            let mut tool_calls = Vec::<serde_json::Value>::new();
            let mut function_responses = Vec::<serde_json::Value>::new();

            for (part_index, part) in parts.iter().enumerate() {
                if let Some(function_call) = part.get("functionCall") {
                    let name = function_call
                        .get("name")
                        .and_then(|name| name.as_str())
                        .unwrap_or("unknown");
                    let id = function_call
                        .get("id")
                        .and_then(|id| id.as_str())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("{name}_{part_index}"));
                    let args =
                        function_call.get("args").cloned().unwrap_or_else(|| serde_json::json!({}));
                    tool_calls.push(serde_json::json!({
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": serde_json::to_string(&args).unwrap_or_else(|_| "{}".to_string()),
                        },
                    }));
                }

                if let Some(function_response) = part.get("functionResponse") {
                    let name = function_response
                        .get("name")
                        .and_then(|name| name.as_str())
                        .unwrap_or("unknown");
                    let response = function_response
                        .get("response")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({}));
                    let mut message = serde_json::json!({
                        "role": "tool",
                        "name": name,
                        "content": response,
                    });
                    if let Some(id) = function_response.get("id").and_then(|id| id.as_str()) {
                        message["tool_call_id"] = serde_json::Value::String(id.to_string());
                    }
                    function_responses.push(message);
                }
            }

            if !function_responses.is_empty() {
                messages.extend(function_responses);
                continue;
            }

            match role {
                "model" => {
                    let mut message = serde_json::json!({
                        "role": "assistant",
                        "content": if text.is_empty() {
                            serde_json::Value::Null
                        } else {
                            serde_json::Value::String(text)
                        },
                    });
                    if !tool_calls.is_empty() {
                        message["tool_calls"] = serde_json::Value::Array(tool_calls);
                    }
                    messages.push(message);
                }
                _ => {
                    if !text.is_empty() {
                        messages.push(serde_json::json!({
                            "role": "user",
                            "content": text,
                        }));
                    }
                }
            }
        }
    }

    // Translate Gemini's native tool declarations
    // (`tools[].functionDeclarations[]`) into the OpenAI `tools[].function`
    // shape. gemini-cli sends its full tool catalog on every turn; carrying it
    // through means the scenario player sees a non-empty `tools` array, which is
    // what drives the request-archive capture (and version-drift detection) in
    // `handle_scenario_request`. Without this the payload is `{model, messages}`
    // only and gemini's tools are never recorded into the cross-version corpus.
    let openai_tools: Vec<serde_json::Value> = body
        .get("tools")
        .and_then(|tools| tools.as_array())
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool.get("functionDeclarations").and_then(|d| d.as_array()))
                .flatten()
                .map(|decl| {
                    let mut function = serde_json::Map::new();
                    if let Some(name) = decl.get("name") {
                        function.insert("name".to_string(), name.clone());
                    }
                    if let Some(description) = decl.get("description") {
                        function.insert("description".to_string(), description.clone());
                    }
                    if let Some(parameters) =
                        decl.get("parameters").or_else(|| decl.get("parametersJsonSchema"))
                    {
                        function.insert("parameters".to_string(), parameters.clone());
                    }
                    serde_json::json!({
                        "type": "function",
                        "function": serde_json::Value::Object(function),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let mut payload = serde_json::json!({
        "model": model,
        "messages": messages,
    });
    if !openai_tools.is_empty() {
        payload["tools"] = serde_json::Value::Array(openai_tools);
    }
    payload
}

fn openai_chat_response_to_gemini_payload(payload: &serde_json::Value) -> serde_json::Value {
    let candidates = payload
        .get("choices")
        .and_then(|choices| choices.as_array())
        .map(|choices| {
            choices
                .iter()
                .map(|choice| {
                    let message = choice.get("message").cloned().unwrap_or_else(|| {
                        serde_json::json!({
                            "role": "assistant",
                            "content": ""
                        })
                    });
                    let mut parts = Vec::<serde_json::Value>::new();

                    match message.get("content") {
                        Some(serde_json::Value::String(text)) if !text.is_empty() => {
                            parts.push(serde_json::json!({ "text": text }));
                        }
                        Some(serde_json::Value::Array(blocks)) => {
                            let text = blocks
                                .iter()
                                .filter_map(|block| {
                                    block.get("text").and_then(|text| text.as_str())
                                })
                                .filter(|text| !text.is_empty())
                                .collect::<Vec<_>>()
                                .join("\n");
                            if !text.is_empty() {
                                parts.push(serde_json::json!({ "text": text }));
                            }
                        }
                        _ => {}
                    }

                    if let Some(tool_calls) =
                        message.get("tool_calls").and_then(|tool_calls| tool_calls.as_array())
                    {
                        for tool_call in tool_calls {
                            let Some(function) = tool_call.get("function") else {
                                continue;
                            };
                            let name = function
                                .get("name")
                                .and_then(|name| name.as_str())
                                .unwrap_or("unknown");
                            let args = function
                                .get("arguments")
                                .and_then(|arguments| arguments.as_str())
                                .and_then(|arguments| serde_json::from_str(arguments).ok())
                                .unwrap_or_else(|| serde_json::json!({}));
                            let mut function_call = serde_json::json!({
                                "name": name,
                                "args": args,
                            });
                            if let Some(id) = tool_call.get("id").and_then(|id| id.as_str()) {
                                function_call["id"] = serde_json::Value::String(id.to_string());
                            }
                            parts.push(serde_json::json!({
                                "functionCall": function_call,
                            }));
                        }
                    }

                    if parts.is_empty() {
                        parts.push(serde_json::json!({ "text": "" }));
                    }

                    serde_json::json!({
                        "content": {
                            "role": "model",
                            "parts": parts,
                        },
                        "finishReason": "STOP",
                    })
                })
                .collect::<Vec<_>>()
        })
        .filter(|candidates| !candidates.is_empty())
        .unwrap_or_else(|| {
            vec![serde_json::json!({
                "content": {
                    "role": "model",
                    "parts": [{ "text": "" }],
                },
                "finishReason": "STOP",
            })]
        });

    let mut gemini = serde_json::json!({
        "candidates": candidates,
        "usageMetadata": {
            "promptTokenCount": payload
                .get("usage")
                .and_then(|usage| usage.get("prompt_tokens"))
                .and_then(|value| value.as_u64())
                .unwrap_or(0),
            "candidatesTokenCount": payload
                .get("usage")
                .and_then(|usage| usage.get("completion_tokens"))
                .and_then(|value| value.as_u64())
                .unwrap_or(0),
            "totalTokenCount": payload
                .get("usage")
                .and_then(|usage| usage.get("total_tokens"))
                .and_then(|value| value.as_u64())
                .unwrap_or(0),
        },
    });
    // Gemini reports cache reads as `cachedContentTokenCount`, a subset of
    // `promptTokenCount` exactly as Chat's `cached_tokens` is of `prompt_tokens`
    // (https://ai.google.dev/api/generate-content#UsageMetadata). Added only when
    // the scenario scripted cache usage, so unscripted output is unchanged.
    if let Some(cached) = payload
        .pointer("/usage/prompt_tokens_details/cached_tokens")
        .and_then(|value| value.as_u64())
    {
        gemini["usageMetadata"]["cachedContentTokenCount"] = serde_json::json!(cached);
    }
    gemini
}

fn gemini_sse_payload(payload: &serde_json::Value) -> String {
    format!("data: {}\n\n", payload)
}

#[derive(Clone, Copy)]
enum GeminiResponseEnvelope {
    Native,
    AntiGravityCloudCode,
}

impl GeminiResponseEnvelope {
    fn response_payload(self, payload: &serde_json::Value) -> serde_json::Value {
        match self {
            Self::Native => payload.clone(),
            Self::AntiGravityCloudCode => {
                let mut response = payload.clone();
                if let Some(candidates) =
                    response.get_mut("candidates").and_then(serde_json::Value::as_array_mut)
                {
                    for candidate in candidates {
                        let has_function_call = candidate
                            .pointer("/content/parts")
                            .and_then(serde_json::Value::as_array)
                            .is_some_and(|parts| {
                                parts.iter().any(|part| part.get("functionCall").is_some())
                            });
                        if has_function_call {
                            // Cloud Code's unified gateway uses OTHER for a
                            // valid function-call turn. agy waits for that
                            // gateway-specific terminal state before dispatch.
                            candidate["finishReason"] = serde_json::json!("OTHER");
                        }
                    }
                }
                serde_json::json!({
                    "response": response,
                    "traceId": "",
                    "metadata": {},
                })
            }
        }
    }

    fn sse_payload(self, payload: &serde_json::Value) -> String {
        gemini_sse_payload(&self.response_payload(payload))
    }
}

fn antigravity_generate_request(
    body: &serde_json::Value,
) -> Result<(String, serde_json::Value), &'static str> {
    let model = body
        .get("model")
        .and_then(serde_json::Value::as_str)
        .filter(|model| !model.trim().is_empty())
        .ok_or("missing non-empty `model`")?;
    let request = body
        .get("request")
        .filter(|request| request.is_object())
        .cloned()
        .ok_or("missing object-valued `request`")?;
    Ok((model.to_string(), request))
}

fn extract_gemini_expected_events(
    payload: &serde_json::Value,
    start_index: usize,
) -> Vec<ah_core::expected_events::ExpectedEvent> {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let mut events = Vec::new();
    let Some(candidates) = payload.get("candidates").and_then(|candidates| candidates.as_array())
    else {
        return events;
    };

    for candidate in candidates {
        let Some(parts) = candidate
            .get("content")
            .and_then(|content| content.get("parts"))
            .and_then(|parts| parts.as_array())
        else {
            continue;
        };

        for part in parts {
            let Some(function_call) = part.get("functionCall") else {
                continue;
            };
            let name = function_call
                .get("name")
                .and_then(|name| name.as_str())
                .unwrap_or("unknown")
                .to_string();
            let id = function_call
                .get("id")
                .and_then(|id| id.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| format!("gemini_{}_{}", name, start_index + events.len()));
            let args = function_call.get("args").cloned().unwrap_or_else(|| serde_json::json!({}));

            events.push(ExpectedEvent::new(
                id,
                start_index + events.len(),
                name,
                args,
                ApiFormat::Gemini,
            ));
        }
    }

    events
}

#[cfg(test)]
fn extract_gemini_expected_events_from_sse(
    sse_data: &str,
    start_index: usize,
) -> Vec<ah_core::expected_events::ExpectedEvent> {
    let mut events = Vec::new();
    for line in sse_data.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Ok(payload) = serde_json::from_str::<serde_json::Value>(data) {
            events.extend(extract_gemini_expected_events(
                &payload,
                start_index + events.len(),
            ));
        }
    }
    events
}

fn gemini_text_indicates_failed_tool_result(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() {
        return false;
    }

    let lower = text.to_ascii_lowercase();
    lower.starts_with("error:")
        || lower.starts_with("error ")
        || lower.starts_with("failed:")
        || lower.starts_with("failure:")
        || lower.starts_with("exception:")
        || lower.starts_with("traceback")
        || lower.contains("permission denied")
        || lower.contains("no such file or directory")
        || lower.contains("tool execution failed")
        || lower.contains("command failed")
        || lower.contains("failed to ")
}

fn gemini_value_indicates_failed_tool_result(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(text) => gemini_text_indicates_failed_tool_result(text),
        serde_json::Value::Array(values) => {
            values.iter().any(gemini_value_indicates_failed_tool_result)
        }
        serde_json::Value::Object(object) => object.iter().any(|(key, value)| {
            let key = key.to_ascii_lowercase();
            match key.as_str() {
                "success" => value.as_bool() == Some(false),
                "is_error" | "failed" => value.as_bool() == Some(true),
                "status" => value.as_str().is_some_and(|status| {
                    matches!(
                        status.trim().to_ascii_lowercase().as_str(),
                        "error" | "failed" | "failure" | "errored"
                    )
                }),
                "error" => match value {
                    serde_json::Value::Null => false,
                    serde_json::Value::Bool(value) => *value,
                    serde_json::Value::String(text) => {
                        let text = text.trim();
                        !text.is_empty()
                            && !matches!(
                                text.to_ascii_lowercase().as_str(),
                                "false" | "none" | "null"
                            )
                    }
                    serde_json::Value::Array(values) => {
                        values.iter().any(gemini_value_indicates_failed_tool_result)
                    }
                    serde_json::Value::Object(object) => !object.is_empty(),
                    _ => false,
                },
                _ => gemini_value_indicates_failed_tool_result(value),
            }
        }),
        _ => false,
    }
}

fn gemini_value_indicates_incomplete_tool_result(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(text) => {
            text.contains("<command with shellId:")
                && text.contains(" is still running after ")
                && text.contains("The command is still running")
        }
        serde_json::Value::Array(values) => {
            values.iter().any(gemini_value_indicates_incomplete_tool_result)
        }
        serde_json::Value::Object(object) => {
            object.values().any(gemini_value_indicates_incomplete_tool_result)
        }
        _ => false,
    }
}

fn extract_gemini_tool_result_events(
    request_body: &serde_json::Value,
    start_index: usize,
) -> Vec<ah_core::expected_events::ExpectedEvent> {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let mut events = Vec::new();
    let Some(contents) = request_body.get("contents").and_then(|contents| contents.as_array())
    else {
        return events;
    };

    for content in contents {
        let Some(parts) = content.get("parts").and_then(|parts| parts.as_array()) else {
            continue;
        };
        for part in parts {
            let Some(function_response) = part.get("functionResponse") else {
                continue;
            };
            let response = function_response
                .get("response")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            if gemini_value_indicates_failed_tool_result(&response)
                || gemini_value_indicates_incomplete_tool_result(&response)
            {
                continue;
            }

            let name = function_response
                .get("name")
                .and_then(|name| name.as_str())
                .unwrap_or("unknown")
                .to_string();
            let id = function_response
                .get("id")
                .and_then(|id| id.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!("gemini_result_{}_{}", name, start_index + events.len())
                });

            events.push(ExpectedEvent::new(
                id,
                start_index + events.len(),
                name,
                serde_json::json!({}),
                ApiFormat::Gemini,
            ));
        }
    }

    events
}

fn extract_and_broadcast_gemini_events(
    payload: &serde_json::Value,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventRequest>>,
) {
    for event in extract_gemini_expected_events(payload, 0) {
        let event_data = ExpectedEventData::from_expected_event(&event, session_id);
        if let Err(e) = llm_api_proxy::notification_socket::send_expected_event(tx, event_data) {
            tracing::warn!(
                "Failed to broadcast expected event from Gemini response: {:?}",
                e
            );
        } else {
            tracing::debug!(
                "Broadcasted expected event from Gemini response: tool={}, id={}, session={}",
                event.tool_name,
                event.id,
                session_id
            );
        }
    }
}

fn extract_and_broadcast_gemini_tool_results(
    request_body: &serde_json::Value,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventRequest>>,
) {
    for event in extract_gemini_tool_result_events(request_body, 0) {
        let event_data = ExpectedEventData::from_expected_event(&event, session_id);
        if let Err(e) = llm_api_proxy::notification_socket::send_tool_result_event(tx, event_data) {
            tracing::warn!(
                "Failed to broadcast Gemini tool-result completion event: {:?}",
                e
            );
        } else {
            tracing::debug!(
                "Broadcasted Gemini tool-result completion event: tool={}, id={}, session={}",
                event.tool_name,
                event.id,
                session_id
            );
        }
    }
}

fn parse_gemini_model_method(model_method: &str) -> (&str, bool) {
    if let Some(model) = model_method.strip_suffix(":streamGenerateContent") {
        (model, true)
    } else if let Some(model) = model_method.strip_suffix(":generateContent") {
        (model, false)
    } else {
        (model_method, false)
    }
}

/// Detect a gemini-cli *internal structured-output* request and return the JSON
/// schema it expects the model to satisfy.
///
/// gemini-cli issues auxiliary `generateContent` calls that are NOT part of the
/// user conversation — most notably its `ModelRouterService` complexity
/// classifier (a "Task Routing AI" that scores 1-100), and similar
/// next-speaker / summarization probes. These are marked by
/// `generationConfig.responseMimeType == "application/json"` and carry a
/// `responseJsonSchema` (or legacy `responseSchema`) the reply must conform to.
///
/// The scripted proxy answers these with a synthesized, schema-conforming JSON
/// document *without advancing scenario playback*, so a real agent's internal
/// machinery cannot derail or consume the canonical scenario timeline — exactly
/// analogous to [`is_openai_chat_session_title_request`]. This keeps the Gemini
/// wire a general, faithful serving of gemini-cli's request pattern rather than
/// a test-specific special case.
fn gemini_structured_output_schema(body: &serde_json::Value) -> Option<serde_json::Value> {
    let generation_config = body.get("generationConfig")?;
    let mime = generation_config.get("responseMimeType").and_then(|v| v.as_str())?;
    if !mime.eq_ignore_ascii_case("application/json") {
        return None;
    }
    Some(
        generation_config
            .get("responseJsonSchema")
            .or_else(|| generation_config.get("responseSchema"))
            .cloned()
            .unwrap_or(serde_json::Value::Null),
    )
}

/// Synthesize a minimal JSON value conforming to a Gemini `responseJsonSchema`.
///
/// Gemini schemas are a subset of JSON Schema using upper-case `type` tokens
/// (`OBJECT`, `STRING`, `INTEGER`, …). Objects fill every `required` property
/// (falling back to all declared properties when none are marked required);
/// scalars take benign defaults (numbers → `1`, so a router classifier keeps to
/// its lowest-risk branch). This is intentionally schema-driven rather than
/// hard-coded to any single classifier so the proxy satisfies whatever
/// structured-output probe an agent happens to send.
fn synthesize_json_for_gemini_schema(schema: &serde_json::Value) -> serde_json::Value {
    if let Some(first) = schema.get("enum").and_then(|e| e.as_array()).and_then(|e| e.first()) {
        return first.clone();
    }
    let ty = schema
        .get("type")
        .and_then(|t| t.as_str())
        .map(|t| t.to_ascii_uppercase())
        .unwrap_or_default();
    match ty.as_str() {
        "OBJECT" => {
            let mut obj = serde_json::Map::new();
            if let Some(props) = schema.get("properties").and_then(|p| p.as_object()) {
                let required: Vec<String> = schema
                    .get("required")
                    .and_then(|r| r.as_array())
                    .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                for (key, child) in props {
                    if required.is_empty() || required.contains(key) {
                        obj.insert(key.clone(), synthesize_json_for_gemini_schema(child));
                    }
                }
            }
            serde_json::Value::Object(obj)
        }
        "ARRAY" => {
            let min = schema.get("minItems").and_then(|m| m.as_u64()).unwrap_or(0);
            let mut arr = Vec::new();
            if min > 0 {
                if let Some(items) = schema.get("items") {
                    for _ in 0..min {
                        arr.push(synthesize_json_for_gemini_schema(items));
                    }
                }
            }
            serde_json::Value::Array(arr)
        }
        "INTEGER" | "NUMBER" => serde_json::json!(1),
        "BOOLEAN" => serde_json::Value::Bool(false),
        // STRING and any unrecognized type → empty-string placeholder.
        _ => serde_json::Value::String(String::new()),
    }
}

/// Build a native Gemini `generateContent` response whose single text part
/// carries `json_text` (the serialized structured-output answer). Gemini returns
/// structured output as JSON text in an ordinary model part.
fn gemini_structured_response_payload(json_text: &str) -> serde_json::Value {
    serde_json::json!({
        "candidates": [{
            "content": { "role": "model", "parts": [{ "text": json_text }] },
            "finishReason": "STOP",
            "index": 0,
        }],
        "usageMetadata": {
            "promptTokenCount": 0,
            "candidatesTokenCount": 0,
            "totalTokenCount": 0,
        },
    })
}

/// Handle Google Gemini GenerateContent requests.
///
/// The scenario engine is chat-shaped internally, so this translates Gemini's
/// native `contents[].parts[].functionCall/functionResponse` conversation into
/// an OpenAI Chat-like request, then converts the scenario response back to the
/// native Gemini response shape.
async fn handle_gemini_generate_content(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    Path(model_method): Path<String>,
    headers: HeaderMap,
    axum::extract::Json(body): axum::extract::Json<serde_json::Value>,
    event_tx: EventSender,
) -> Response {
    handle_gemini_generate_content_inner(
        proxy,
        model_method,
        headers,
        body,
        event_tx,
        GeminiResponseEnvelope::Native,
    )
    .await
}

async fn handle_antigravity_stream_generate_content(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    headers: HeaderMap,
    axum::extract::Json(body): axum::extract::Json<serde_json::Value>,
    event_tx: EventSender,
) -> Response {
    let (model, request) = match antigravity_generate_request(&body) {
        Ok(request) => request,
        Err(message) => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                axum::Json(serde_json::json!({
                    "error": { "message": message, "status": "INVALID_ARGUMENT" }
                })),
            )
                .into_response();
        }
    };

    // agy opens every conversation with a title-generator request on the
    // `<model>-executor` model: no tools, system prompt "You are a
    // conversation title generator...". It is NOT part of the scenario
    // timeline — answering it from scenario playback consumes the scripted
    // turn (the title request gets "The answer is 4." as the title) and the
    // real turn then reads past the end of the timeline: agy 1.2.3 rejects
    // each empty response ("model output must contain either output text or
    // tool calls") and retries ~21 times, writing bare PLANNER_RESPONSE rows
    // the session watcher can project nothing from. Serve a synthesized
    // title WITHOUT advancing playback (mirrors the gemini-cli
    // structured-probe short-circuit and the OpenAI session-title bypass).
    // agy 1.5.5 sends the same probe on the planner model instead, and marks
    // it in the envelope as `requestType: "checkpoint"`.
    let checkpoint = body.get("requestType").and_then(|kind| kind.as_str()) == Some("checkpoint");
    if let Some(title) = antigravity_title_request(&model, checkpoint, &request) {
        let gemini_payload = serde_json::json!({
            "candidates": [{
                "content": {"role": "model", "parts": [{"text": title}]},
                "finishReason": "STOP",
                "index": 0,
            }],
        });
        tracing::debug!(
            model,
            "Answering agy title request without advancing scenario"
        );
        return proxy_response_to_axum_response(ProxyResponse {
            status: 200,
            payload: serde_json::Value::Null,
            headers: std::collections::HashMap::from([
                ("content-type".to_string(), "text/event-stream".to_string()),
                ("cache-control".to_string(), "no-cache".to_string()),
            ]),
            sse_data: Some(
                GeminiResponseEnvelope::AntiGravityCloudCode.sse_payload(&gemini_payload),
            ),
            serving_credential_account: None,
            provider_original: None,
            spend_signals: Vec::new(),
            rate_limit_absorbed: None,
            overload_delivery: None,
        });
    }

    handle_gemini_generate_content_inner(
        proxy,
        format!("{model}:streamGenerateContent"),
        headers,
        request,
        event_tx,
        GeminiResponseEnvelope::AntiGravityCloudCode,
    )
    .await
}

/// Recognize agy's conversation-title request and synthesize its title.
///
/// All three signals must hold: the `-executor` model suffix agy uses for
/// the title call, an empty tool surface (real turns offer the tool
/// catalog), and the title-generator system prompt (verbatim from wire
/// captures). Returns the synthesized title (first five words of the latest
/// user text), or `None` when the request is a real turn.
/// The title agy's title probe should get, when `request` is that probe: no
/// tools, the title-generator system prompt, and either the `-executor` model
/// (agy 1.2.3) or an envelope marked `requestType: "checkpoint"` (agy 1.5.5,
/// which sends it on the planner model).
fn antigravity_title_request(
    model: &str,
    checkpoint: bool,
    request: &serde_json::Value,
) -> Option<String> {
    if !model.ends_with("-executor") && !checkpoint {
        return None;
    }
    let has_tools = request
        .get("tools")
        .and_then(|tools| tools.as_array())
        .is_some_and(|tools| !tools.is_empty());
    if has_tools {
        return None;
    }
    let system_text = request
        .get("systemInstruction")
        .and_then(|instruction| instruction.get("parts"))
        .and_then(|parts| parts.as_array())
        .map(|parts| gemini_parts_text(parts))
        .unwrap_or_default();
    if !system_text.contains("conversation title generator") {
        return None;
    }
    let user_text = request
        .get("contents")
        .and_then(|contents| contents.as_array())
        .into_iter()
        .flatten()
        .filter(|content| content.get("role").and_then(|role| role.as_str()) != Some("model"))
        .filter_map(|content| content.get("parts").and_then(|parts| parts.as_array()))
        .map(|parts| gemini_parts_text(parts))
        .rfind(|text| !text.is_empty())
        .unwrap_or_default();
    let title = user_text.split_whitespace().take(5).collect::<Vec<_>>().join(" ");
    Some(if title.is_empty() {
        "Mock Title".to_string()
    } else {
        title
    })
}

async fn handle_gemini_generate_content_inner(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    model_method: String,
    headers: HeaderMap,
    body: serde_json::Value,
    event_tx: EventSender,
    response_envelope: GeminiResponseEnvelope,
) -> Response {
    tracing::info!("Received Gemini GenerateContent request");
    let proxy_guard = proxy.read().await;
    let (model, stream_response) = parse_gemini_model_method(&model_method);

    let mode = if proxy_guard.is_scenario_mode() {
        llm_api_proxy::proxy::ProxyMode::Scenario
    } else {
        llm_api_proxy::proxy::ProxyMode::Live
    };

    let mut request_headers = extract_session_headers_for_proxy(&headers);
    normalize_gemini_headers(&mut request_headers);
    let request_id = format!("req-{}", uuid::Uuid::new_v4());

    // gemini-cli issues internal structured-output probes (the model-router
    // complexity classifier, next-speaker checks, …) that are not part of the
    // conversation. In scenario mode answer them with a synthesized,
    // schema-conforming JSON WITHOUT advancing scenario playback, so they cannot
    // consume or derail the canonical timeline (mirrors the OpenAI
    // session-title short-circuit).
    if mode == llm_api_proxy::proxy::ProxyMode::Scenario {
        if let Some(schema) = gemini_structured_output_schema(&body) {
            let synthesized = synthesize_json_for_gemini_schema(&schema);
            let json_text =
                serde_json::to_string(&synthesized).unwrap_or_else(|_| "{}".to_string());
            let gemini_payload = gemini_structured_response_payload(&json_text);
            tracing::debug!(
                request_id = %request_id,
                model,
                "Answering gemini structured-output probe without advancing scenario"
            );
            if stream_response {
                return proxy_response_to_axum_response(ProxyResponse {
                    status: 200,
                    payload: serde_json::Value::Null,
                    headers: std::collections::HashMap::from([
                        ("content-type".to_string(), "text/event-stream".to_string()),
                        ("cache-control".to_string(), "no-cache".to_string()),
                    ]),
                    sse_data: Some(response_envelope.sse_payload(&gemini_payload)),
                    serving_credential_account: None,
                    provider_original: None,
                    spend_signals: Vec::new(),
                    rate_limit_absorbed: None,
                    overload_delivery: None,
                });
            }
            return proxy_response_to_axum_response(ProxyResponse {
                status: 200,
                payload: response_envelope.response_payload(&gemini_payload),
                headers: std::collections::HashMap::new(),
                sse_data: None,
                serving_credential_account: None,
                provider_original: None,
                spend_signals: Vec::new(),
                rate_limit_absorbed: None,
                overload_delivery: None,
            });
        }
    }

    let openai_payload = gemini_generate_content_to_openai_chat(&body, model);

    if let Some(tx) = &event_tx {
        extract_and_broadcast_gemini_tool_results(&body, &request_id, tx);
    }

    let proxy_request = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
        mode,
        payload: openai_payload,
        headers: request_headers,
        request_id: request_id.clone(),
        streaming: false,
    };

    let result = proxy_guard.proxy_request(proxy_request).await;
    // NI-AREQ3: this handler answers an error with its own envelope, so
    // the agent never reads the provider's `401`; the recorder learns of
    // the refused login from the proxy instead.
    broadcast_login_rejected(event_tx.as_deref(), &result, &request_id);
    match result {
        Ok(response) => {
            let gemini_payload = openai_chat_response_to_gemini_payload(&response.payload);
            if let Some(tx) = &event_tx {
                llm_api_proxy::spend_gate::send_signals(tx, &response.spend_signals);
                extract_and_broadcast_gemini_events(&gemini_payload, &request_id, tx);
            }

            if stream_response {
                proxy_response_to_axum_response(ProxyResponse {
                    status: response.status,
                    payload: serde_json::Value::Null,
                    headers: std::collections::HashMap::from([
                        ("content-type".to_string(), "text/event-stream".to_string()),
                        ("cache-control".to_string(), "no-cache".to_string()),
                    ]),
                    sse_data: Some(response_envelope.sse_payload(&gemini_payload)),
                    serving_credential_account: None,
                    provider_original: None,
                    spend_signals: Vec::new(),
                    rate_limit_absorbed: None,
                    overload_delivery: None,
                })
            } else {
                proxy_response_to_axum_response(ProxyResponse {
                    status: response.status,
                    payload: response_envelope.response_payload(&gemini_payload),
                    headers: std::collections::HashMap::new(),
                    sse_data: None,
                    serving_credential_account: None,
                    provider_original: None,
                    spend_signals: Vec::new(),
                    rate_limit_absorbed: None,
                    overload_delivery: None,
                })
            }
        }
        Err(e) => {
            tracing::error!("Gemini proxy error: {}", e);
            axum::response::Json(serde_json::json!({
                "error": {
                    "message": format!("Proxy error: {}", e),
                    "status": "INTERNAL",
                }
            }))
            .into_response()
        }
    }
}

/// Handle OpenAI chat completion requests.
///
/// When `event_tx` is provided, this handler extracts tool_use blocks from the
/// LLM response and broadcasts them as expected events before returning the
/// response to the client. This enables the snapshot daemon to prepare for
/// anticipated filesystem modifications.
async fn handle_chat_completion(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    headers: HeaderMap,
    axum::extract::Json(body): axum::extract::Json<serde_json::Value>,
    event_tx: EventSender,
    capture_all_llm_requests: bool,
    sub_agent_tracker: Option<SharedSubAgentTracker>,
) -> Response {
    tracing::info!("Received OpenAI chat completion request");
    let proxy_guard = proxy.read().await;

    // Determine mode based on proxy configuration
    let mode = if proxy_guard.is_scenario_mode() {
        llm_api_proxy::proxy::ProxyMode::Scenario
    } else {
        llm_api_proxy::proxy::ProxyMode::Live
    };

    // Extract relevant headers for session lookup
    let request_headers = extract_headers_for_proxy(&headers);

    // Count messages in the request for LLM tracking
    let message_count = body
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|a| a.len() as u32)
        .unwrap_or(0);

    // Check for sub-agent boundary before proxying the request
    if capture_all_llm_requests {
        if let (Some(tracker), Some(tx)) = (&sub_agent_tracker, &event_tx) {
            let session_id = request_headers
                .get("authorization")
                .or_else(|| request_headers.get("api-key"))
                .cloned()
                .unwrap_or_else(|| "unknown".to_string());
            check_sub_agent_boundary(&body, &session_id, tracker, tx);
        }
    }

    // Create a proxy request from the incoming body
    let streaming = body.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
    let request_id = format!("req-{}", uuid::Uuid::new_v4());
    if mode == llm_api_proxy::proxy::ProxyMode::Scenario
        && is_openai_chat_session_title_request(&body)
    {
        tracing::debug!(
            request_id,
            "Returning synthetic title response without advancing scenario playback"
        );
        return proxy_response_to_axum_response(synthetic_openai_chat_text_response(
            "File creation task",
            streaming,
            body.get("model").and_then(serde_json::Value::as_str),
        ));
    }

    if let Some(tx) = &event_tx {
        extract_and_broadcast_openai_chat_tool_results(&body, &request_id, tx);
    }
    let proxy_request = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
        mode,
        payload: body,
        headers: request_headers,
        request_id: request_id.clone(),
        streaming,
    };

    // Process the request through the proxy
    let result = proxy_guard.proxy_request(proxy_request).await;
    // NI-AREQ3: this handler answers an error with its own envelope, so
    // the agent never reads the provider's `401`; the recorder learns of
    // the refused login from the proxy instead.
    broadcast_login_rejected(event_tx.as_deref(), &result, &request_id);
    match result {
        Ok(response) => {
            // Extract and broadcast expected events from the response
            if let Some(tx) = &event_tx {
                llm_api_proxy::spend_gate::send_signals(tx, &response.spend_signals);
                if let Some(sse_data) = response.provider_sse_data() {
                    extract_and_broadcast_openai_chat_sse_events(sse_data, &request_id, tx);
                } else {
                    extract_and_broadcast_openai_events(
                        response.provider_payload(),
                        &request_id,
                        tx,
                    );
                }

                // Capture full LLM request/response if enabled
                if capture_all_llm_requests {
                    broadcast_llm_api_call_openai(
                        response.provider_payload(),
                        &request_id,
                        message_count,
                        response.serving_credential_account.as_deref(),
                        tx,
                    );
                }
            }
            proxy_response_to_axum_response(response)
        }
        Err(e) => {
            tracing::error!("Proxy error: {}", e);
            axum::response::Json(serde_json::json!({
                "error": {
                    "message": format!("Proxy error: {}", e),
                    "type": "internal_error"
                }
            }))
            .into_response()
        }
    }
}

/// When a session prepared at `now` expires at the latest: `now` plus its
/// maximum lifetime, or the latest time `chrono` can name for a lifetime
/// beyond it (never a panic).
fn session_expires_at(
    now: chrono::DateTime<chrono::Utc>,
    max_lifetime: std::time::Duration,
) -> chrono::DateTime<chrono::Utc> {
    chrono::Duration::from_std(max_lifetime)
        .ok()
        .and_then(|lifetime| now.checked_add_signed(lifetime))
        .unwrap_or(chrono::DateTime::<chrono::Utc>::MAX_UTC)
}

/// The message of a `/prepare-session` field that does not parse: the field
/// and the kind of failure, never serde's own text. serde quotes the
/// offending value (`invalid type: string "…", expected …`), and these
/// fields carry credential material: provider headers and API keys, and the
/// daemon's breakage outbox token in `session_account_binding.breakage_outbox`
/// (Account Limits Dashboard AL26). The launcher may print an error it gets
/// back, so the response must not quote any of it.
fn prepare_session_parse_error(field: &str, error: &serde_json::Error) -> String {
    let kind = match error.classify() {
        serde_json::error::Category::Data => "a value has the wrong type or is not allowed",
        serde_json::error::Category::Syntax | serde_json::error::Category::Eof => {
            "it is not well-formed"
        }
        serde_json::error::Category::Io => "it could not be read",
    };
    format!("Invalid {field}: {kind}")
}

/// Handle session preparation requests
async fn handle_prepare_session(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    axum::extract::Json(body): axum::extract::Json<serde_json::Value>,
) -> axum::response::Json<serde_json::Value> {
    tracing::info!("Received prepare-session request");

    // Extract required fields
    let api_key = match body.get("api_key").and_then(|v| v.as_str()) {
        Some(key) => key.to_string(),
        None => {
            return axum::response::Json(serde_json::json!({
                "error": {
                    "message": "Missing required field: api_key",
                    "type": "validation_error"
                }
            }));
        }
    };

    // Parse providers
    let providers: Vec<ExtendedProviderDefinition> = match body.get("providers") {
        Some(providers_value) => match serde_json::from_value(providers_value.clone()) {
            Ok(providers) => providers,
            Err(e) => {
                return axum::response::Json(serde_json::json!({
                    "error": {
                        "message": prepare_session_parse_error("providers", &e),
                        "type": "validation_error"
                    }
                }));
            }
        },
        None => {
            return axum::response::Json(serde_json::json!({
                "error": {
                    "message": "Missing required field: providers",
                    "type": "validation_error"
                }
            }));
        }
    };

    // Parse model mappings
    let model_mappings: Vec<ModelMapping> = match body.get("model_mappings") {
        Some(mappings_value) => match serde_json::from_value(mappings_value.clone()) {
            Ok(mappings) => mappings,
            Err(e) => {
                return axum::response::Json(serde_json::json!({
                    "error": {
                        "message": prepare_session_parse_error("model_mappings", &e),
                        "type": "validation_error"
                    }
                }));
            }
        },
        None => Vec::new(), // Optional field, defaults to empty
    };

    // Parse default provider
    let default_provider = match body.get("default_provider").and_then(|v| v.as_str()) {
        Some(provider) => provider.to_string(),
        None => {
            return axum::response::Json(serde_json::json!({
                "error": {
                    "message": "Missing required field: default_provider",
                    "type": "validation_error"
                }
            }));
        }
    };

    // Validate that all model mappings reference valid providers
    let provider_names: std::collections::HashSet<String> =
        providers.iter().map(|p| p.provider.name.clone()).collect();
    for mapping in &model_mappings {
        if !provider_names.contains(&mapping.provider) {
            return axum::response::Json(serde_json::json!({
                "error": {
                    "message": format!("Model mapping references unknown provider '{}'", mapping.provider),
                    "type": "validation_error"
                }
            }));
        }
    }

    // Validate that default provider exists
    if !provider_names.contains(&default_provider) {
        return axum::response::Json(serde_json::json!({
            "error": {
                "message": format!("Default provider '{}' is not in the providers list", default_provider),
                "type": "validation_error"
            }
        }));
    }

    let proxy_guard = proxy.read().await;
    let auto_switch_enabled = body
        .get("auto_switch_enabled")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);

    // RAR5: the rate/usage-limit wait-out policy and the Agent Harbor session
    // the proxy session serves (its bound account and repository LLM policy).
    let rate_limit_wait_out: llm_api_proxy::rate_limit_wait::RateLimitWaitSettings =
        match body.get("rate_limit_wait_out") {
            None | Some(serde_json::Value::Null) => Default::default(),
            Some(value) => match serde_json::from_value(value.clone()) {
                Ok(settings) => settings,
                Err(e) => {
                    return axum::response::Json(serde_json::json!({
                        "error": {
                            "message": prepare_session_parse_error("rate_limit_wait_out", &e),
                            "type": "validation_error"
                        }
                    }));
                }
            },
        };
    let session_account_binding: Option<llm_api_proxy::rate_limit_wait::SessionAccountBinding> =
        match body.get("session_account_binding") {
            None | Some(serde_json::Value::Null) => None,
            Some(value) => match serde_json::from_value(value.clone()) {
                Ok(binding) => Some(binding),
                Err(e) => {
                    return axum::response::Json(serde_json::json!({
                        "error": {
                            "message": prepare_session_parse_error("session_account_binding", &e),
                            "type": "validation_error"
                        }
                    }));
                }
            },
        };

    // Prepare the session
    match proxy_guard
        .prepare_configured_session(
            api_key.clone(),
            providers,
            model_mappings,
            default_provider,
            auto_switch_enabled,
            llm_api_proxy::proxy::SessionLimits {
                settings: rate_limit_wait_out,
                binding: session_account_binding,
            },
        )
        .await
    {
        Ok(session_id) => {
            // The real upper bound: no session outlives its maximum lifetime.
            let expires_at =
                session_expires_at(chrono::Utc::now(), proxy_guard.session_max_lifetime());
            // Agent Notification Channel M9: the session's first-response
            // `ah agent notifications` bootstrap, when the launcher resolved one. It
            // never fails the session: a session without its monitor still does
            // its work, so a refused bootstrap is reported and logged instead.
            let monitor_bootstrap = match body.get("monitor_bootstrap") {
                None | Some(serde_json::Value::Null) => "absent".to_string(),
                Some(spec) => match serde_json::from_value::<
                    ah_domain_types::monitor_bootstrap::MonitorBootstrapSpec,
                >(spec.clone())
                {
                    Ok(spec) => {
                        match proxy_guard.register_monitor_bootstrap(api_key.clone(), spec).await {
                            Ok(()) => "enabled".to_string(),
                            Err(error) => {
                                tracing::warn!(
                                    component = "llm-api-proxy",
                                    operation = "monitor_bootstrap",
                                    "not bootstrapping ah agent notifications for this session: {error:#}"
                                );
                                format!("disabled: {error:#}")
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            component = "llm-api-proxy",
                            operation = "monitor_bootstrap",
                            "ignoring a monitor_bootstrap spec that does not parse: {error}"
                        );
                        format!("disabled: {error}")
                    }
                },
            };
            // Agent Notification Channel M5: the session's response notes, when
            // the launcher resolved the `proxy-inject` tier for it. Like the
            // bootstrap, a refused spec is reported, never a failed session.
            let proxy_note = match body.get("proxy_note") {
                None | Some(serde_json::Value::Null) => "absent".to_string(),
                Some(spec) => match serde_json::from_value::<
                    ah_domain_types::proxy_note::ProxyNoteSpec,
                >(spec.clone())
                {
                    Ok(spec) => match proxy_guard.register_note_injector(api_key, spec).await {
                        Ok(()) => "enabled".to_string(),
                        Err(error) => {
                            tracing::warn!(
                                component = "llm-api-proxy",
                                operation = "proxy_note",
                                "not adding notes to this session's responses: {error:#}"
                            );
                            format!("disabled: {error:#}")
                        }
                    },
                    Err(error) => {
                        tracing::warn!(
                            component = "llm-api-proxy",
                            operation = "proxy_note",
                            "ignoring a proxy_note spec that does not parse: {error}"
                        );
                        format!("disabled: {error}")
                    }
                },
            };
            axum::response::Json(serde_json::json!({
                "status": "success",
                "session_id": session_id,
                "expires_at": expires_at.to_rfc3339(),
                "monitor_bootstrap": monitor_bootstrap,
                "proxy_note": proxy_note
            }))
        }
        Err(e) => {
            tracing::error!("Session preparation error: {e:#}");
            axum::response::Json(serde_json::json!({
                "error": {
                    "message": format!("Session preparation failed: {e:#}"),
                    "type": "internal_error"
                }
            }))
        }
    }
}

/// Handle session end requests
async fn handle_end_session(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    axum::extract::Json(body): axum::extract::Json<serde_json::Value>,
) -> axum::response::Json<serde_json::Value> {
    tracing::info!("Received end-session request");

    // Extract required fields
    let api_key = match body.get("api_key").and_then(|v| v.as_str()) {
        Some(key) => key.to_string(),
        None => {
            return axum::response::Json(serde_json::json!({
                "error": {
                    "message": "Missing required field: api_key",
                    "type": "validation_error"
                }
            }));
        }
    };

    let proxy_guard = proxy.read().await;

    // End the session
    match proxy_guard.end_session(&api_key).await {
        Ok(()) => axum::response::Json(serde_json::json!({
            "status": "success",
            "message": "Session ended"
        })),
        Err(e) => {
            tracing::error!("Session end error: {}", e);
            axum::response::Json(serde_json::json!({
                "error": {
                    "message": format!("Session end failed: {}", e),
                    "type": "internal_error"
                }
            }))
        }
    }
}

/// Handle `GET /v1/models/{model_id}` — the OpenAI "retrieve model" route.
///
/// A client that validates its configured model before it will start needs this
/// route, and the listing route is not a substitute: GitHub Copilot's BYOK mode
/// asks for the model BY ID and treats any non-2xx as "this provider does not
/// serve that model", so a mock that routed only `/v1/models` refused every id —
/// including the ones its own listing advertised.
///
/// The answer is derived from the listing rather than from a fixed table, so the
/// two can never disagree: an id the listing carries is returned as that model's
/// descriptor, and an id it does not carry is a 404 with the OpenAI error shape,
/// which is what a real provider returns for an unknown model. A mock that
/// answered 200 to everything would let a test pass while the agent asked for a
/// model the scenario never mentions.
async fn handle_retrieve_model(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    Path(model_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    use axum::response::IntoResponse;
    tracing::info!(model = %model_id, "Received GET /v1/models/{{model}} request");
    let proxy_guard = proxy.read().await;
    let request_headers = extract_headers_for_proxy(&headers);

    let listing = match proxy_guard.list_models(&request_headers).await {
        Ok(response) => response,
        Err(e) => {
            tracing::error!("Models endpoint error: {}", e);
            return axum::response::Json(serde_json::json!({
                "error": {
                    "message": format!("Models endpoint error: {}", e),
                    "type": "internal_error"
                }
            }))
            .into_response();
        }
    };

    let matched = listing
        .payload
        .get("data")
        .and_then(|data| data.as_array())
        .into_iter()
        .flatten()
        .find(|model| model.get("id").and_then(|id| id.as_str()) == Some(model_id.as_str()))
        .cloned();

    match matched {
        Some(model) => axum::response::Json(model).into_response(),
        None => {
            tracing::warn!(
                model = %model_id,
                "Model is not in this scenario's listing; answering 404 as a provider would"
            );
            (
                axum::http::StatusCode::NOT_FOUND,
                axum::response::Json(serde_json::json!({
                    "error": {
                        "message": format!("The model '{model_id}' does not exist"),
                        "type": "invalid_request_error",
                        "param": "model",
                        "code": "model_not_found"
                    }
                })),
            )
                .into_response()
        }
    }
}

/// Handle GET /v1/models requests.
///
/// Returns a list of available models. In scenario mode, returns a synthetic
/// list from config. In live mode, forwards to the upstream provider.
async fn handle_list_models(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    headers: HeaderMap,
) -> Response {
    tracing::info!("Received GET /v1/models request");
    let proxy_guard = proxy.read().await;
    let request_headers = extract_headers_for_proxy(&headers);

    match proxy_guard.list_models(&request_headers).await {
        Ok(response) => proxy_response_to_axum_response(response),
        Err(e) => {
            tracing::error!("Models endpoint error: {}", e);
            axum::response::Json(serde_json::json!({
                "error": {
                    "message": format!("Models endpoint error: {}", e),
                    "type": "internal_error"
                }
            }))
            .into_response()
        }
    }
}

/// Publish the prevented-halt evidence of one request whose provider
/// overloads the proxy absorbed (`ProxyResponse::rate_limit_absorbed`), for
/// the recorder to write as an AHR `ProxyRateLimitAbsorbed` event.
fn broadcast_rate_limit_absorbed(
    absorbed: Option<&llm_api_proxy::proxy::RateLimitAbsorbed>,
    request_id: &str,
    tx: &broadcast::Sender<ExpectedEventRequest>,
) {
    let Some(absorbed) = absorbed.filter(|absorbed| absorbed.attempts > 0) else {
        return;
    };
    let event = llm_api_proxy::notification_socket::RateLimitAbsorbedData {
        session_id: Vec::new(),
        upstream_request_id: request_id.as_bytes().to_vec(),
        attempts: absorbed.attempts,
        cumulative_wait_ms: absorbed.cumulative_wait_ms,
        received_at_ns: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos() as u64)
            .unwrap_or(0),
        reason: llm_api_proxy::notification_socket::hold_reason_code(absorbed.reason),
    };
    if let Err(error) =
        llm_api_proxy::notification_socket::send_rate_limit_absorbed_event(tx, event)
    {
        tracing::warn!(%error, "Could not publish the absorbed-overload notification");
    }
}

// ---------------------------------------------------------------------------
// HD-AREQ5: the forwarding proxy's LLM traffic capture
// ---------------------------------------------------------------------------

/// The Responses WebSocket as the forwarding proxy's handler uses it, with
/// each turn captured as one exchange (HD-AREQ5): the turn's request frame,
/// then every text frame sent back, up to the turn's terminal event.
struct CapturingWebSocket {
    socket: axum::extract::ws::WebSocket,
    monitors: Option<(
        llm_api_proxy::traffic_capture::ExchangeMonitors,
        Arc<broadcast::Sender<ExpectedEventRequest>>,
    )>,
    upgrade_headers: Vec<(String, String)>,
    turn: Option<llm_api_proxy::traffic_capture::ObservedExchange>,
}

impl CapturingWebSocket {
    async fn recv(&mut self) -> Option<Result<axum::extract::ws::Message, axum::Error>> {
        self.socket.recv().await
    }

    /// Send a frame; a text frame is part of the turn's response, and the
    /// turn's terminal event publishes it.
    async fn send(&mut self, message: axum::extract::ws::Message) -> Result<(), axum::Error> {
        let mut terminal = false;
        if let (Some(turn), axum::extract::ws::Message::Text(text)) = (self.turn.as_mut(), &message)
        {
            turn.push_response_frame(text.as_bytes());
            terminal = serde_json::from_str::<serde_json::Value>(text.as_str())
                .ok()
                .and_then(|event| {
                    event.get("type").and_then(|kind| kind.as_str()).map(str::to_owned)
                })
                .is_some_and(|kind| {
                    matches!(
                        kind.as_str(),
                        "response.completed"
                            | "response.done"
                            | "response.failed"
                            | "response.incomplete"
                            | "error"
                    )
                });
        }
        let result = self.socket.send(message).await;
        if terminal {
            if let Some(turn) = self.turn.take() {
                turn.complete();
            }
        }
        result
    }

    /// Start capturing a turn whose request frame is `request`. A turn still
    /// open (it never reached a terminal event) is published incomplete.
    fn begin_turn(&mut self, path: &str, request: &serde_json::Value) {
        drop(self.turn.take());
        let Some((monitors, tx)) = &self.monitors else {
            return;
        };
        self.turn = monitors.begin(
            tx,
            llm_api_proxy::traffic_capture::ExchangeStart {
                transport: llm_api_proxy::traffic_capture::TrafficTransport::WebSocket,
                method: "GET",
                host: "",
                path,
                inference: true,
                request_headers: self.upgrade_headers.clone(),
                request_body: serde_json::to_vec(request).unwrap_or_default(),
            },
        );
        if let Some(turn) = self.turn.as_mut() {
            turn.set_response_head(101, std::iter::empty());
            // This handler emits no `LlmApiCall` for a turn: the exchange
            // emits the one that links it to an `LlmRequest`.
            let _ = turn.link_llm_request();
        }
    }
}

/// A header of a lowercase-keyed (or mixed-case) header map, by name.
fn header_value_ci<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// The Responses-over-WebSocket form of an HTTP error answer: a wrapped
/// `error` event carrying the status, the body's `error` object and the
/// retry delay, which Codex maps back to the HTTP error it stands for
/// (`codex-rs/codex-api/src/endpoint/responses_websocket.rs`).
fn wrapped_websocket_error_event(
    status: u16,
    body: &serde_json::Value,
    retry_after: Option<&str>,
) -> serde_json::Value {
    let mut event = serde_json::json!({
        "type": "error",
        "status": status,
        "error": body.get("error").cloned().unwrap_or_else(|| body.clone()),
    });
    if let Some(retry_after) = retry_after {
        event["headers"] = serde_json::json!({"retry-after": retry_after});
    }
    event
}

/// The provider's error answer, relayed as the provider sent it: its status,
/// its body (JSON when it parses as JSON), and its `Retry-After`.
fn provider_error_passthrough(
    status: u16,
    body: &str,
    headers: &HashMap<String, String>,
) -> Response {
    use axum::http::header;
    let status =
        axum::http::StatusCode::from_u16(status).unwrap_or(axum::http::StatusCode::BAD_GATEWAY);
    let content_type = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.as_str())
        .unwrap_or("application/json");
    let mut builder = Response::builder().status(status).header(header::CONTENT_TYPE, content_type);
    if let Some((_, retry_after)) =
        headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
    {
        builder = builder.header(header::RETRY_AFTER, retry_after.as_str());
    }
    builder.body(axum::body::Body::from(body.to_string())).unwrap_or_else(|_| {
        (
            axum::http::StatusCode::BAD_GATEWAY,
            "invalid provider error",
        )
            .into_response()
    })
}

/// Handle OpenAI Responses API requests.
///
/// The OpenAI Responses API uses SSE streaming with typed events like:
/// - response.created
/// - response.output_text.delta
/// - response.output_item.done
/// - response.completed
///
/// When `event_tx` is provided, this handler extracts function_call items from
/// the response and broadcasts them as expected events.
///
/// See: https://platform.openai.com/docs/api-reference/responses-streaming
fn openai_responses_failed_event(error_message: String, model: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "type": "response.failed",
        "sequence_number": 0,
        "response": {
            "id": format!("resp_{}", uuid::Uuid::new_v4()),
            "object": "response",
            "created_at": chrono::Utc::now().timestamp(),
            "model": model.filter(|value| !value.is_empty()).map(str::to_owned).unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("openai")),
            "status": "failed",
            "output": [],
            "error": {
                "code": "server_error",
                "message": error_message,
                "type": "internal_error"
            }
        }
    })
}

/// Build the shared HTTP/WebSocket Responses route used at both the canonical
/// `/v1/responses` endpoint and the host-only `/responses` compatibility path.
fn openai_responses_method_router(
    proxy: Arc<tokio::sync::RwLock<LlmApiProxy>>,
    event_tx: EventSender,
    capture_all: bool,
) -> MethodRouter {
    let proxy_for_http = proxy.clone();
    let event_tx_for_http = event_tx.clone();
    post(move |headers: HeaderMap, body| {
        handle_openai_responses(
            proxy_for_http.clone(),
            headers,
            body,
            event_tx_for_http.clone(),
            capture_all,
            false,
        )
    })
    .get(
        move |headers: HeaderMap,
              admitted: Option<axum::Extension<llm_api_proxy::client_auth::AdmittedSessionKey>>,
              ws: axum::extract::WebSocketUpgrade| {
            let request_headers = extract_session_headers_for_proxy(&headers);
            let role_headers = responses_websocket_role_headers(&headers);
            let event_tx = event_tx.clone();
            let proxy = proxy.clone();
            let admitted = admitted.map(|axum::Extension(key)| key.key().to_string());
            async move {
                // Refused before the protocol switch, so nothing is routed.
                if let Some(refusal) = ended_session_refusal(&proxy, &request_headers).await {
                    return refusal;
                }
                let session = websocket_session(&proxy, &request_headers, admitted).await;
                // The connection runs in a task of its own: it carries the
                // session that admitted the upgrade, if one did.
                let admitted_session = llm_api_proxy::proxy::admitted_session();
                ws.on_upgrade(move |socket| {
                    llm_api_proxy::proxy::with_admitted_session(
                        admitted_session,
                        handle_openai_responses_websocket(
                            proxy,
                            socket,
                            request_headers,
                            role_headers,
                            event_tx,
                            session,
                        ),
                    )
                })
            }
        },
    )
}

/// The `/responses/compact` route of the scenario test server (EP16): the same
/// handler as `/responses`, told it is serving the unary compaction endpoint.
fn openai_responses_compact_router(
    proxy: Arc<tokio::sync::RwLock<LlmApiProxy>>,
    event_tx: EventSender,
) -> MethodRouter {
    post(move |headers: HeaderMap, body| {
        handle_openai_responses(proxy.clone(), headers, body, event_tx.clone(), false, true)
    })
}

async fn handle_openai_responses(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    headers: HeaderMap,
    axum::extract::Json(body): axum::extract::Json<serde_json::Value>,
    event_tx: EventSender,
    _capture_all_llm_requests: bool,
    compact_endpoint: bool,
) -> Response {
    tracing::info!(compact_endpoint, "Received OpenAI Responses API request");
    let proxy_guard = proxy.read().await;

    // Determine mode based on proxy configuration
    let mode = if proxy_guard.is_scenario_mode() {
        llm_api_proxy::proxy::ProxyMode::Scenario
    } else {
        llm_api_proxy::proxy::ProxyMode::Live
    };

    // Extract relevant headers for session lookup
    let mut request_headers = extract_headers_for_proxy(&headers);

    // OpenAI Responses API always uses streaming, except the unary
    // `/responses/compact` endpoint (EP16), whose request carries no `stream`
    // field and whose answer is one JSON document. The scenario player sees a
    // payload and headers rather than the path, so the endpoint travels on an
    // internal header no client can set (it is not in the extracted list).
    let streaming =
        !compact_endpoint && body.get("stream").and_then(|s| s.as_bool()).unwrap_or(true);
    if compact_endpoint {
        request_headers.insert(
            llm_api_proxy::compaction::REQUEST_ENDPOINT_HEADER.to_string(),
            llm_api_proxy::compaction::RESPONSES_COMPACT_PATH.to_string(),
        );
    }
    let request_id = format!("req-{}", uuid::Uuid::new_v4());
    let request_payload_for_events = body.clone();
    // HD-AREQ6: whose turn this request is, for the held overload sequence.
    let role_headers: Vec<(String, String)> = request_headers
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let proxy_request = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAIResponses,
        mode,
        payload: body,
        headers: request_headers,
        request_id: request_id.clone(),
        streaming,
    };

    // Process through the proxy and return the response (including SSE data)
    let result = proxy_guard.proxy_request(proxy_request).await;
    broadcast_login_rejected(event_tx.as_deref(), &result, &request_id);
    // HD-AREQ6: what this answer delivers to the session's held overload
    // sequence, reported once the handler has handed the answer over.
    let delivered = rewriting_overload_delivery(&result);
    let sequences = proxy_guard.overload_sequences().clone();
    let response = match result {
        Ok(mut response) => {
            // HTTP Responses requests carry their tool catalog on every turn,
            // unlike the WebSocket transport where Codex sends it once in a
            // warmup frame. Namespace the generated calls before either
            // broadcasting or returning them so Codex 0.144 can dispatch
            // collaboration tools instead of rejecting a bare `spawn_agent`
            // call as unsupported.
            if let Some(namespaces) =
                openai_responses_declared_tool_namespaces(&request_payload_for_events)
            {
                apply_openai_responses_tool_namespaces_to_response(&mut response, &namespaces);
            }
            if let Some(tx) = &event_tx {
                // Tool-result notifications must be broadcast before returning the
                // next model response so snapshots anchor after the completed tool
                // and before the agent renders the next assistant/tool segment.
                extract_and_broadcast_openai_responses_tool_results(
                    &request_payload_for_events,
                    &request_id,
                    tx,
                );
                // Extract and broadcast expected events from SSE data or JSON payload.
                // For Responses API, we need to handle both streaming SSE and non-streaming JSON.
                if let Some(sse_data) = response.provider_sse_data() {
                    extract_and_broadcast_openai_responses_sse_events(sse_data, &request_id, tx);
                } else {
                    extract_and_broadcast_openai_responses_events(
                        response.provider_payload(),
                        &request_id,
                        tx,
                    );
                }
                broadcast_rate_limit_absorbed(
                    response.rate_limit_absorbed.as_ref(),
                    &request_id,
                    tx,
                );
                llm_api_proxy::spend_gate::send_signals(tx, &response.spend_signals);
            }
            proxy_response_to_axum_response(response)
        }
        // The provider's own error answer — an overload the proxy stopped
        // absorbing (with the `Retry-After` it added), or a failure retrying
        // cannot fix — reaches the agent unchanged: same status, same body,
        // same retry delay (`specs/Halt-Discovery.md` § "Provider overload
        // absorption"). Re-wrapping it as a proxy `response.failed` would hide
        // the code the agent classifies it by.
        Err(llm_api_proxy::error::Error::Provider {
            status,
            message,
            headers,
            ..
        }) if !compact_endpoint => provider_error_passthrough(status, &message, &headers),
        Err(e) if compact_endpoint => {
            tracing::error!("Proxy error on /responses/compact: {}", e);
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                axum::Json(serde_json::json!({
                    "error": {"message": format!("Proxy error: {e}"), "type": "server_error"}
                })),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!("Proxy error: {}", e);
            // Return error in OpenAI Responses API format.
            //
            // `response.failed` carries the same response metadata envelope as
            // other Responses lifecycle events. Strict clients deserialize that
            // full envelope before surfacing the proxy error, so a skeletal
            // `{status,error}` response masks the real failure as a JSON shape
            // error (e.g. `missing field created_at`).
            let error_event = openai_responses_failed_event(
                format!("Proxy error: {}", e),
                request_payload_for_events.get("model").and_then(|value| value.as_str()),
            );
            // Return as SSE event stream
            use axum::http::header;
            Response::builder()
                .status(axum::http::StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .header(header::CACHE_CONTROL, "no-cache")
                .body(axum::body::Body::from(format!(
                    "event: response.failed\ndata: {}\n\n",
                    error_event
                )))
                .unwrap()
        }
    };
    sequences.publish(
        event_tx.as_deref(),
        "",
        &role_headers,
        llm_api_proxy::notification_socket::overload_hold_transports::REWRITING_HTTP,
        delivered,
    );
    response
}

/// What one Responses answer of the request-rewriting proxy delivers to the
/// session's held overload sequence (`llm_api_proxy::overload_sequence`): the
/// overload hand-off or a rewrite after output the proxy recorded, else an
/// answer or a failure by its status. The proxy publishes no session id on
/// this path: its notification socket belongs to the recorder that started
/// it, as for its absorbed overloads.
/// Publish the provider refusing the agent's login (NI-AREQ3,
/// `specs/Session-Activity-States.md` § An expired login): `result` is a
/// provider `401` (`Error::Provider`; the proxy's own refusals are other
/// errors) that is not the organization refusal
/// ([`llm_api_proxy::notification_socket::passes_on_login_rejection`]).
/// The Responses handlers pass it on to the agent unchanged; the Anthropic
/// messages, chat completions and Gemini handlers answer it with their own
/// `200` error envelope (issues/2026-12-11-the-rewriting-proxy-answers-a-
/// provider-401-with-a-200-envelope-on-three-routes.org), so there the
/// notice is the only sign of the refused login.
fn broadcast_login_rejected(
    tx: Option<&broadcast::Sender<ExpectedEventRequest>>,
    result: &Result<llm_api_proxy::proxy::ProxyResponse, llm_api_proxy::error::Error>,
    request_id: &str,
) {
    let (
        Some(tx),
        Err(llm_api_proxy::error::Error::Provider {
            status,
            message,
            provider,
            ..
        }),
    ) = (tx, result)
    else {
        return;
    };
    if !llm_api_proxy::notification_socket::passes_on_login_rejection(
        *status,
        false,
        message.as_bytes(),
    ) {
        return;
    }
    let event = llm_api_proxy::notification_socket::LoginRejectedData {
        session_id: Vec::new(),
        upstream_request_id: request_id.as_bytes().to_vec(),
        provider_host: provider.as_bytes().to_vec(),
        received_at_ns: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos() as u64)
            .unwrap_or(0),
    };
    if let Err(error) = llm_api_proxy::notification_socket::send_login_rejected_event(tx, event) {
        tracing::warn!(%error, "Could not publish the login-rejected notification");
    }
}

fn rewriting_overload_delivery(
    result: &Result<llm_api_proxy::proxy::ProxyResponse, llm_api_proxy::error::Error>,
) -> llm_api_proxy::overload_sequence::Delivered {
    use llm_api_proxy::overload_sequence::Delivered;
    match result {
        Ok(response) => response.overload_delivery.unwrap_or(if response.status < 400 {
            Delivered::Answered
        } else {
            Delivered::Failed
        }),
        Err(error) => llm_api_proxy::proxy::overload_handoff_of_error(error)
            .map_or(Delivered::Failed, Delivered::HandOff),
    }
}

/// The handshake headers of a Responses WebSocket that say whose turns the
/// socket carries (HD-AREQ6): the agent's own word on the role, which holds
/// for every turn of the socket, for the held overload sequence
/// (`llm_api_proxy::overload_sequence::takes_part`).
///
/// They are kept apart from the headers the handler acts on
/// ([`extract_session_headers_for_proxy`]), which go upstream with each turn.
fn responses_websocket_role_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| {
            ah_llm_cost::live_usage::ROLE_HEADERS
                .iter()
                .any(|kept| name.as_str().eq_ignore_ascii_case(kept))
        })
        .filter_map(|(name, value)| {
            Some((name.as_str().to_string(), value.to_str().ok()?.to_string()))
        })
        .collect()
}

/// The `401` for a request whose session key names a session that has
/// ended or expired, before it opens a stream or a WebSocket; `None` for a
/// live, unknown or absent key. Requests routed later are refused by the
/// proxy's routing as well.
async fn ended_session_refusal(
    proxy: &std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    headers: &std::collections::HashMap<String, String>,
) -> Option<Response> {
    let key = LlmApiProxy::session_api_key(headers)?;
    let lookup = proxy.read().await.session_lookup(&key).await;
    if !matches!(lookup, llm_api_proxy::proxy::SessionLookup::Ended) {
        return None;
    }
    tracing::warn!(
        event = "llm_proxy_ended_session_refused",
        "refused a request: the session its key names has ended or expired"
    );
    let body = serde_json::json!({
        "type": "error",
        "error": {
            "type": "authentication_error",
            "code": "session_ended",
            "message": "the session this request names has ended or expired; prepare a new \
                        session",
        }
    });
    Some((axum::http::StatusCode::UNAUTHORIZED, axum::Json(body)).into_response())
}

/// The prepared session a Responses WebSocket belongs to: the one whose key
/// admitted it (`AdmittedSessionKey`), or else the one its upgrade's key
/// names while it is prepared. `None` for a connection of no session.
async fn websocket_session(
    proxy: &std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    upgrade_headers: &std::collections::HashMap<String, String>,
    admitted: Option<String>,
) -> Option<String> {
    if admitted.is_some() {
        return admitted;
    }
    let key = LlmApiProxy::session_api_key(upgrade_headers)?;
    let prepared = proxy.read().await.get_session_config(&key).await.is_some();
    prepared.then_some(key)
}

/// Handle WebSocket connections on `/v1/responses`.
///
/// Newer versions of the Codex agent (v0.118+) use WebSocket instead of HTTP POST
/// for the Responses API. The client sends a JSON request as a text message and
/// receives SSE-style events back as text messages.
///
/// `session`: the prepared session the connection belongs to
/// ([`websocket_session`]); each turn is refused, and the connection
/// closed, once it has ended or expired, so no turn falls back to the
/// proxy's own provider key.
async fn handle_openai_responses_websocket(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    socket: axum::extract::ws::WebSocket,
    upgrade_headers: std::collections::HashMap<String, String>,
    role_headers: Vec<(String, String)>,
    event_tx: EventSender,
    session: Option<String>,
) {
    use axum::extract::ws::Message;

    // HD-AREQ5 and HD-AREQ2: each turn is one observed exchange — captured
    // when the session keeps its LLM traffic in its AHR file, and watched for
    // silence when the session watches for it.
    let monitors = proxy.read().await.exchange_monitors().clone();
    let mut socket = CapturingWebSocket {
        socket,
        monitors: (!monitors.is_empty()).then_some(monitors).zip(event_tx.clone()),
        upgrade_headers: upgrade_headers
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
        turn: None,
    };

    tracing::info!("WebSocket connection opened for /v1/responses");

    // Codex 0.144 advertises some runtime tools inside named namespaces on its
    // one-time warmup frame, then omits the catalog from generated turns. The
    // Responses API requires the same namespace on returned function-call
    // items so Codex can route the call to the matching local handler.
    let mut declared_tool_namespaces = std::collections::HashMap::new();

    // Process multiple requests on the same WebSocket connection.
    // Codex sends a warmup request (`generate: false`) first, then the real
    // turn request on the same connection. Each request is a text message
    // containing a JSON `{"type": "response.create", ...}` envelope.
    loop {
        // Wait for the next request message from the client
        let request_body: serde_json::Value = loop {
            match socket.recv().await {
                Some(Ok(Message::Text(text))) => match serde_json::from_str(&text) {
                    Ok(val) => break val,
                    Err(e) => {
                        tracing::warn!("Invalid JSON in WebSocket message: {}", e);
                        let _ = socket.send(Message::Close(None)).await;
                        return;
                    }
                },
                Some(Ok(Message::Ping(data))) => {
                    let _ = socket.send(Message::Pong(data)).await;
                    continue;
                }
                Some(Ok(Message::Close(_))) => {
                    tracing::info!("WebSocket closed by client");
                    return;
                }
                Some(Ok(_)) => continue,
                Some(Err(e)) => {
                    tracing::warn!("WebSocket receive error: {}", e);
                    return;
                }
                None => {
                    tracing::info!("WebSocket connection ended");
                    return;
                }
            }
        };

        tracing::info!("Received WebSocket request for OpenAI Responses API");
        if let Some(key) = &session {
            let live = proxy.read().await.get_session_config(key).await.is_some();
            if !live {
                tracing::warn!(
                    event = "llm_proxy_websocket_session_ended",
                    "refused a WebSocket turn: the session the connection was opened for has \
                     ended or expired"
                );
                let refusal = serde_json::json!({
                    "type": "error",
                    "status": 401,
                    "error": {
                        "type": "authentication_error",
                        "code": "session_ended",
                        "message": "the session this connection was opened for has ended or \
                                    expired; open a new connection with a live session key",
                    }
                });
                let _ = socket.send(Message::Text(refusal.to_string().into())).await;
                let _ = socket.send(Message::Close(None)).await;
                return;
            }
        }
        socket.begin_turn("/v1/responses", &request_body);

        // Codex wraps WebSocket messages in {"type": "response.create", ...}.
        // Unwrap the envelope if present so the scenario player sees the same
        // payload shape as HTTP POST requests.
        let payload =
            if request_body.get("type").and_then(|t| t.as_str()) == Some("response.create") {
                let mut obj = request_body.clone();
                if let Some(map) = obj.as_object_mut() {
                    map.remove("type");
                    map.remove("client_metadata");
                }
                obj
            } else {
                request_body.clone()
            };

        // Handle warmup requests: Codex sends `"generate": false` to pre-warm
        // the WebSocket connection without expecting a real response.
        let is_warmup = payload.get("generate").and_then(|v| v.as_bool()) == Some(false);

        if is_warmup {
            if let Some(namespaces) = openai_responses_declared_tool_namespaces(&payload) {
                declared_tool_namespaces = namespaces;
            }

            // New Codex WebSocket clients send the tool catalog only on this
            // warmup frame. Observe it without advancing scenario playback so
            // tool validation and request-fixture capture see the same catalog
            // that an HTTP request would carry at the top level.
            let observation = {
                let proxy_guard = proxy.read().await;
                if proxy_guard.is_scenario_mode() {
                    let request = llm_api_proxy::proxy::ProxyRequest {
                        client_format: llm_api_proxy::converters::ApiFormat::OpenAIResponses,
                        mode: llm_api_proxy::proxy::ProxyMode::Scenario,
                        payload: payload.clone(),
                        headers: upgrade_headers.clone(),
                        request_id: format!("req-{}", uuid::Uuid::new_v4()),
                        streaming: true,
                    };
                    proxy_guard.observe_scenario_request(&request).await
                } else {
                    Ok(())
                }
            };
            if let Err(error) = observation {
                tracing::error!(%error, "WebSocket warmup observation failed");
                let error_msg = serde_json::json!({
                    "type": "error",
                    "error": { "message": format!("Proxy error: {error}") }
                });
                let _ = socket.send(Message::Text(error_msg.to_string().into())).await;
                continue;
            }

            let response_id = format!("resp-{}", uuid::Uuid::new_v4());
            let created = serde_json::json!({
                "type": "response.created",
                "response": {
                    "id": &response_id,
                    "created_at": chrono::Utc::now().timestamp(),
                    "model": payload
                        .get("model")
                        .and_then(|value| value.as_str())
                        .map(str::to_owned).unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("openai")),
                    "status": "in_progress"
                }
            });
            let completed = serde_json::json!({
                "type": "response.completed",
                "response": {
                    "id": &response_id,
                    "status": "completed",
                    "output": [],
                    "usage": {
                        "input_tokens": 0,
                        "input_tokens_details": { "cached_tokens": 0 },
                        "output_tokens": 0,
                        "output_tokens_details": { "reasoning_tokens": 0 },
                        "total_tokens": 0
                    }
                }
            });
            let _ = socket
                .send(Message::Text(
                    serde_json::to_string(&created).unwrap().into(),
                ))
                .await;
            let _ = socket
                .send(Message::Text(
                    serde_json::to_string(&completed).unwrap().into(),
                ))
                .await;
            // Don't close -- wait for the next request on this connection
            continue;
        }

        // Process the request through the proxy. Acquire and release the proxy
        // lock within a limited scope so it doesn't span the WebSocket send phase.
        let result = {
            let proxy_guard = proxy.read().await;
            let mode = if proxy_guard.is_scenario_mode() {
                llm_api_proxy::proxy::ProxyMode::Scenario
            } else {
                llm_api_proxy::proxy::ProxyMode::Live
            };
            let request_id = format!("req-{}", uuid::Uuid::new_v4());
            let request_payload_for_events = payload.clone();
            let proxy_request = llm_api_proxy::proxy::ProxyRequest {
                client_format: llm_api_proxy::converters::ApiFormat::OpenAIResponses,
                mode,
                payload,
                headers: upgrade_headers.clone(),
                request_id: request_id.clone(),
                streaming: true,
            };
            (
                request_id,
                request_payload_for_events,
                proxy_guard.proxy_request(proxy_request).await,
                proxy_guard.overload_sequences().clone(),
            )
        };

        let (request_id, request_payload_for_events, result, sequences) = result;
        // HD-AREQ6: reported to the session's held overload sequence once the
        // answer has been sent on the socket.
        broadcast_login_rejected(event_tx.as_deref(), &result, "");
        let delivered = rewriting_overload_delivery(&result);
        let publish_delivery = || {
            sequences.publish(
                event_tx.as_deref(),
                "",
                &role_headers,
                llm_api_proxy::notification_socket::overload_hold_transports::REWRITING_WEBSOCKET,
                delivered,
            )
        };

        match result {
            Ok(response) => {
                if let Some(ref tx) = event_tx {
                    extract_and_broadcast_openai_responses_tool_results(
                        &request_payload_for_events,
                        &request_id,
                        tx,
                    );
                    broadcast_rate_limit_absorbed(
                        response.rate_limit_absorbed.as_ref(),
                        &request_id,
                        tx,
                    );
                    llm_api_proxy::spend_gate::send_signals(tx, &response.spend_signals);
                    if let Some(sse_data) = response.provider_sse_data() {
                        extract_and_broadcast_openai_responses_sse_events(
                            sse_data,
                            &request_id,
                            tx,
                        );
                    } else {
                        extract_and_broadcast_openai_responses_events(
                            response.provider_payload(),
                            &request_id,
                            tx,
                        );
                    }
                }

                // An error status (a scripted provider error, or a provider's
                // own error answer) travels over the WebSocket as the wrapped
                // error event the Responses WebSocket protocol uses for it,
                // which Codex maps back to that HTTP status and body
                // (`codex-rs/codex-api/src/endpoint/responses_websocket.rs`,
                // `WrappedWebsocketErrorEvent`).
                if response.status >= 400 && response.sse_data.is_none() {
                    let event = wrapped_websocket_error_event(
                        response.status,
                        &response.payload,
                        header_value_ci(&response.headers, "retry-after"),
                    );
                    if let Err(e) = socket.send(Message::Text(event.to_string().into())).await {
                        tracing::warn!("Failed to send WebSocket message: {}", e);
                        return;
                    }
                    publish_delivery();
                    continue;
                }

                // Send SSE events as WebSocket text messages.
                if let Some(sse_data) = &response.sse_data {
                    for chunk in sse_data.split("\n\n") {
                        let chunk = chunk.trim();
                        if chunk.is_empty() {
                            continue;
                        }
                        let json_data = chunk
                            .lines()
                            .find_map(|line| line.strip_prefix("data: "))
                            .unwrap_or(chunk);
                        if json_data.trim() == "[DONE]" {
                            continue;
                        }
                        let mut event = serde_json::from_str(json_data).unwrap_or_else(|error| {
                            tracing::warn!(%error, "Invalid scenario SSE event for WebSocket");
                            serde_json::Value::String(json_data.to_string())
                        });
                        apply_openai_responses_tool_namespaces(
                            &mut event,
                            &declared_tool_namespaces,
                        );
                        let event = match event {
                            serde_json::Value::String(original) => original,
                            event => event.to_string(),
                        };
                        if let Err(e) = socket.send(Message::Text(event.into())).await {
                            tracing::warn!("Failed to send WebSocket message: {}", e);
                            return;
                        }
                    }
                } else {
                    for mut event in openai_responses_payload_to_ws_events(&response.payload) {
                        apply_openai_responses_tool_namespaces(
                            &mut event,
                            &declared_tool_namespaces,
                        );
                        let json = serde_json::to_string(&event).unwrap_or_default();
                        if let Err(e) = socket.send(Message::Text(json.into())).await {
                            tracing::warn!("Failed to send WebSocket message: {}", e);
                            return;
                        }
                    }
                }
            }
            // The provider's own error answer reaches the agent unchanged, as
            // on the HTTP transport (see `handle_openai_responses`).
            Err(llm_api_proxy::error::Error::Provider {
                status,
                message,
                headers,
                ..
            }) => {
                let body = serde_json::from_str(&message)
                    .unwrap_or_else(|_| serde_json::json!({"error": {"message": message}}));
                let event = wrapped_websocket_error_event(
                    status,
                    &body,
                    header_value_ci(&headers, "retry-after"),
                );
                let _ = socket.send(Message::Text(event.to_string().into())).await;
            }
            Err(e) => {
                tracing::error!("Proxy error in WebSocket handler: {}", e);
                let error_msg = serde_json::json!({
                    "type": "error",
                    "error": { "message": format!("Proxy error: {}", e) }
                });
                let _ = socket
                    .send(Message::Text(
                        serde_json::to_string(&error_msg).unwrap_or_default().into(),
                    ))
                    .await;
            }
        }

        publish_delivery();
        // After sending the response, continue listening for more requests.
        // Codex may send multiple turns on the same WebSocket connection.
    }
}

/// Extract function-name to namespace bindings from a Responses tool catalog.
///
/// Returning `Some(empty)` is intentional: a newly advertised flat catalog
/// clears bindings retained from an earlier warmup on the same connection.
fn openai_responses_declared_tool_namespaces(
    payload: &serde_json::Value,
) -> Option<std::collections::HashMap<String, String>> {
    let tools = llm_api_proxy::scenario::declared_tool_definitions(payload)?;
    let mut namespaces = std::collections::HashMap::new();

    for namespace in tools {
        if namespace.get("type").and_then(serde_json::Value::as_str) != Some("namespace") {
            continue;
        }
        let Some(namespace_name) = namespace.get("name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(children) = namespace.get("tools").and_then(serde_json::Value::as_array) else {
            continue;
        };
        for child in children {
            let Some(tool_name) = child.get("name").and_then(serde_json::Value::as_str) else {
                continue;
            };
            namespaces.insert(tool_name.to_string(), namespace_name.to_string());
        }
    }

    Some(namespaces)
}

/// Add the advertised namespace to every function/custom-call item in a Responses
/// event, including the copy nested under `response.completed.response.output`.
fn apply_openai_responses_tool_namespaces(
    value: &mut serde_json::Value,
    namespaces: &std::collections::HashMap<String, String>,
) {
    match value {
        serde_json::Value::Object(object) => {
            let namespace = matches!(
                object.get("type").and_then(serde_json::Value::as_str),
                Some("function_call" | "custom_tool_call")
            )
            .then(|| object.get("name").and_then(serde_json::Value::as_str))
            .flatten()
            .and_then(|name| namespaces.get(name))
            .cloned();
            if object.get("namespace").is_none() {
                if let Some(namespace) = namespace {
                    object.insert(
                        "namespace".to_string(),
                        serde_json::Value::String(namespace),
                    );
                }
            }
            for child in object.values_mut() {
                apply_openai_responses_tool_namespaces(child, namespaces);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                apply_openai_responses_tool_namespaces(item, namespaces);
            }
        }
        _ => {}
    }
}

/// Add declared tool namespaces to both representations a proxy response may
/// carry. Scenario streaming responses use serialized SSE data, while live or
/// non-streaming providers may return the JSON payload directly.
fn apply_openai_responses_tool_namespaces_to_response(
    response: &mut ProxyResponse,
    namespaces: &std::collections::HashMap<String, String>,
) {
    apply_openai_responses_tool_namespaces(&mut response.payload, namespaces);

    let Some(sse_data) = response.sse_data.as_mut() else {
        return;
    };
    let mut rewritten = String::with_capacity(sse_data.len());
    for chunk in sse_data.split_inclusive('\n') {
        let line_len = chunk.trim_end_matches(['\r', '\n']).len();
        let (line, ending) = chunk.split_at(line_len);
        let Some(data) = line.strip_prefix("data: ") else {
            rewritten.push_str(chunk);
            continue;
        };
        let Ok(mut event) = serde_json::from_str::<serde_json::Value>(data) else {
            rewritten.push_str(chunk);
            continue;
        };
        apply_openai_responses_tool_namespaces(&mut event, namespaces);
        rewritten.push_str("data: ");
        rewritten.push_str(&event.to_string());
        rewritten.push_str(ending);
    }
    *sse_data = rewritten;
}

fn openai_responses_payload_to_ws_events(payload: &serde_json::Value) -> Vec<serde_json::Value> {
    let response_id = payload
        .get("id")
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| format!("resp-{}", uuid::Uuid::new_v4()));
    let created = serde_json::json!({
        "type": "response.created",
        "response": {
            "id": response_id,
            "created_at": chrono::Utc::now().timestamp(),
            "model": payload
                .get("model")
                .and_then(|value| value.as_str())
                .map(str::to_owned).unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("openai")),
            "status": "in_progress"
        }
    });

    let mut events = vec![created];
    let mut completed_output = Vec::new();

    if let Some(output_items) = payload.get("output").and_then(|value| value.as_array()) {
        for (output_index, item) in output_items.iter().enumerate() {
            let normalized = normalize_openai_responses_output_item(item);

            if normalized.get("type").and_then(|value| value.as_str()) == Some("message") {
                let item_id = normalized
                    .get("id")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_string();
                let text_parts = normalized
                    .get("content")
                    .and_then(|value| value.as_array())
                    .map(|content| {
                        content
                            .iter()
                            .enumerate()
                            .filter_map(|(content_index, part)| {
                                (part.get("type").and_then(|value| value.as_str())
                                    == Some("output_text"))
                                .then(|| {
                                    part.get("text")
                                        .and_then(|value| value.as_str())
                                        .map(|text| (content_index, text.to_string()))
                                })
                                .flatten()
                            })
                            .collect::<Vec<_>>()
                    })
                    .filter(|parts| !parts.is_empty())
                    .unwrap_or_else(|| vec![(0, String::new())]);

                events.push(serde_json::json!({
                    "type": "response.output_item.added",
                    "output_index": output_index,
                    "item": {
                        "id": item_id,
                        "type": "message",
                        "role": normalized
                            .get("role")
                            .and_then(|value| value.as_str())
                            .unwrap_or("assistant"),
                        "status": "in_progress",
                        "content": []
                    }
                }));
                for (content_index, text) in text_parts {
                    events.push(serde_json::json!({
                        "type": "response.content_part.added",
                        "item_id": item_id,
                        "output_index": output_index,
                        "content_index": content_index,
                        "part": {
                            "type": "output_text",
                            "text": ""
                        }
                    }));
                    if !text.is_empty() {
                        events.push(serde_json::json!({
                            "type": "response.output_text.delta",
                            "item_id": item_id,
                            "output_index": output_index,
                            "content_index": content_index,
                            "delta": text
                        }));
                    }
                    events.push(serde_json::json!({
                        "type": "response.output_text.done",
                        "item_id": item_id,
                        "output_index": output_index,
                        "content_index": content_index,
                        "text": text
                    }));
                    events.push(serde_json::json!({
                        "type": "response.content_part.done",
                        "item_id": item_id,
                        "output_index": output_index,
                        "content_index": content_index,
                        "part": {
                            "type": "output_text",
                            "text": text
                        }
                    }));
                }
            }

            events.push(serde_json::json!({
                "type": "response.output_item.done",
                "output_index": output_index,
                "item": normalized.clone()
            }));
            completed_output.push(normalized);
        }
    }

    events.push(serde_json::json!({
        "type": "response.completed",
        "response": {
            "id": response_id,
            "status": payload
                .get("status")
                .and_then(|value| value.as_str())
                .unwrap_or("completed"),
            "output": completed_output,
            "usage": normalize_openai_responses_usage(payload.get("usage"))
        }
    }));
    events
}

fn normalize_openai_responses_output_item(item: &serde_json::Value) -> serde_json::Value {
    let mut normalized = item.as_object().cloned().unwrap_or_else(serde_json::Map::new);
    normalized
        .entry("id".to_string())
        .or_insert_with(|| serde_json::json!(format!("msg_{}", uuid::Uuid::new_v4().simple())));
    normalized
        .entry("type".to_string())
        .or_insert_with(|| serde_json::json!("message"));
    normalized
        .entry("role".to_string())
        .or_insert_with(|| serde_json::json!("assistant"));
    normalized
        .entry("status".to_string())
        .or_insert_with(|| serde_json::json!("completed"));

    if normalized
        .get("content")
        .and_then(|value| value.as_array())
        .is_none_or(|content| content.is_empty())
    {
        normalized.insert(
            "content".to_string(),
            serde_json::json!([{ "type": "output_text", "text": "" }]),
        );
    }

    serde_json::Value::Object(normalized)
}

fn normalize_openai_responses_usage(usage: Option<&serde_json::Value>) -> serde_json::Value {
    let input_tokens = usage
        .and_then(|usage| {
            usage
                .get("input_tokens")
                .or_else(|| usage.get("prompt_tokens"))
                .and_then(|value| value.as_i64())
        })
        .unwrap_or(0);
    let output_tokens = usage
        .and_then(|usage| {
            usage
                .get("output_tokens")
                .or_else(|| usage.get("completion_tokens"))
                .and_then(|value| value.as_i64())
        })
        .unwrap_or(0);
    let total_tokens = usage
        .and_then(|usage| usage.get("total_tokens").and_then(|value| value.as_i64()))
        .unwrap_or(input_tokens + output_tokens);

    serde_json::json!({
        "input_tokens": input_tokens,
        "input_tokens_details": {
            "cached_tokens": usage
                .and_then(|usage| usage
                    .get("input_tokens_details")
                    .and_then(|details| details.get("cached_tokens"))
                    .and_then(|value| value.as_i64()))
                .unwrap_or(0)
        },
        "output_tokens": output_tokens,
        "output_tokens_details": {
            "reasoning_tokens": usage
                .and_then(|usage| usage
                    .get("output_tokens_details")
                    .and_then(|details| details.get("reasoning_tokens"))
                    .and_then(|value| value.as_i64()))
                .unwrap_or(0)
        },
        "total_tokens": total_tokens
    })
}

/// Handle OpenAI responses streaming endpoint with deterministic events
async fn handle_openai_responses_stream(
    _proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    Path(response_id): Path<String>,
) -> Sse<impl futures::Stream<Item = Result<Event, Infallible>>> {
    tracing::info!("Streaming responses requested for id={}", response_id);
    let created_event = serde_json::json!({
        "type": "response.created",
        "response": {
            "id": response_id,
            "created_at": chrono::Utc::now().timestamp(),
            "model": ah_domain_types::model_defaults::provider_model("openai"),
            "status": "in_progress"
        }
    });

    let completed_event = serde_json::json!({
        "type": "response.completed",
        "response": {
            "id": response_id,
            "status": "completed"
        }
    });

    let events = stream::iter(vec![
        Ok(Event::default().event("response.created").data(created_event.to_string())),
        Ok(Event::default().event("response.completed").data(completed_event.to_string())),
    ]);

    Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(5)))
}

/// Handle Anthropic messages requests.
///
/// When `event_tx` is provided, this handler extracts tool_use blocks from the
/// LLM response and broadcasts them as expected events before returning the
/// response to the client.
async fn handle_anthropic_messages(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    headers: HeaderMap,
    axum::extract::Json(body): axum::extract::Json<serde_json::Value>,
    event_tx: EventSender,
    capture_all_llm_requests: bool,
    sub_agent_tracker: Option<SharedSubAgentTracker>,
) -> Response {
    tracing::info!("Received Anthropic messages request");
    let proxy_guard = proxy.read().await;

    // Determine mode based on proxy configuration
    let mode = if proxy_guard.is_scenario_mode() {
        llm_api_proxy::proxy::ProxyMode::Scenario
    } else {
        llm_api_proxy::proxy::ProxyMode::Live
    };

    // Extract relevant headers for session lookup
    let request_headers = extract_headers_for_proxy(&headers);

    // Count messages in the request for LLM tracking
    let message_count = body
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|a| a.len() as u32)
        .unwrap_or(0);

    // Check for sub-agent boundary before proxying the request
    if capture_all_llm_requests {
        if let (Some(tracker), Some(tx)) = (&sub_agent_tracker, &event_tx) {
            let session_id = request_headers
                .get("x-api-key")
                .or_else(|| request_headers.get("authorization"))
                .cloned()
                .unwrap_or_else(|| "unknown".to_string());
            check_sub_agent_boundary(&body, &session_id, tracker, tx);
        }
    }

    // Create a proxy request from the incoming body
    let streaming = body.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
    let request_id = format!("req-{}", uuid::Uuid::new_v4());
    let proxy_request = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::Anthropic,
        mode,
        payload: body,
        headers: request_headers,
        request_id: request_id.clone(),
        streaming,
    };

    // Process the request through the proxy
    let result = proxy_guard.proxy_request(proxy_request).await;
    // NI-AREQ3: this handler answers an error with its own envelope, so
    // the agent never reads the provider's `401`; the recorder learns of
    // the refused login from the proxy instead.
    broadcast_login_rejected(event_tx.as_deref(), &result, &request_id);
    match result {
        Ok(response) => {
            // A turn Agent Harbor synthesized (the M9 monitor bootstrap) is not
            // provider output: it is recorded in the bootstrap's audit ledger and
            // never reported as an LLM API call or as model tool use.
            let synthesized = response
                .headers
                .contains_key(ah_domain_types::monitor_bootstrap::SYNTHESIZED_RESPONSE_HEADER);
            // Extract and broadcast expected events from the response.
            // For streaming responses, SSE data contains the events; for non-streaming,
            // the payload contains the complete message with tool_use blocks.
            if let Some(tx) = event_tx.as_ref().filter(|_| !synthesized) {
                // The spend signals of a settled or refused turn
                // (`specs/Spend-Circuit-Breakers.md` §"Boundary 1"): the
                // recorder writes `SpendWarning` and
                // `BudgetCircuitBreakerTripped` from them.
                llm_api_proxy::spend_gate::send_signals(tx, &response.spend_signals);
                if let Some(sse_data) = response.provider_sse_data() {
                    extract_and_broadcast_anthropic_sse_events(sse_data, &request_id, tx);
                } else {
                    extract_and_broadcast_anthropic_events(
                        response.provider_payload(),
                        &request_id,
                        tx,
                    );
                }

                // Capture full LLM request/response if enabled
                if capture_all_llm_requests {
                    broadcast_llm_api_call_anthropic(
                        response.provider_payload(),
                        &request_id,
                        message_count,
                        response.serving_credential_account.as_deref(),
                        tx,
                    );
                }
            }
            proxy_response_to_axum_response(response)
        }
        Err(e) => {
            tracing::error!("Proxy error: {}", e);
            axum::response::Json(serde_json::json!({
                "error": {
                    "message": format!("Proxy error: {}", e),
                    "type": "internal_error"
                }
            }))
            .into_response()
        }
    }
}

// ============================================================================
// Expected Event Extraction and Broadcasting
// ============================================================================
//
// These functions extract tool_use/function_call blocks from LLM responses
// and broadcast them through the notification socket for the snapshot daemon.

/// Extract tool calls from OpenAI Chat Completions response and broadcast as expected events.
///
/// OpenAI Chat Completions format has tool_calls in:
/// `response.choices[].message.tool_calls[]`
///
/// Each tool_call has: `{id, type: "function", function: {name, arguments}}`
fn extract_and_broadcast_openai_events(
    payload: &serde_json::Value,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventRequest>>,
) {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let Some(choices) = payload.get("choices").and_then(|c| c.as_array()) else {
        return;
    };

    let mut event_index = 0u32;
    for choice in choices {
        let Some(message) = choice.get("message") else {
            continue;
        };
        let Some(tool_calls) = message.get("tool_calls").and_then(|t| t.as_array()) else {
            continue;
        };

        for tool_call in tool_calls {
            let id = tool_call.get("id").and_then(|i| i.as_str()).unwrap_or("unknown").to_string();
            let function = tool_call.get("function");
            let name = function
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                .unwrap_or("unknown")
                .to_string();
            let args_str = function
                .and_then(|f| f.get("arguments"))
                .and_then(|a| a.as_str())
                .unwrap_or("{}");
            let args: serde_json::Value =
                serde_json::from_str(args_str).unwrap_or(serde_json::json!({}));

            // Create ExpectedEvent using the existing infrastructure
            let event = ExpectedEvent::new(id, event_index as usize, name, args, ApiFormat::OpenAi);

            // Convert to SSZ notification format
            let event_data = ExpectedEventData::from_expected_event(&event, session_id);

            // Broadcast to listeners (ignore send errors - no subscribers is OK)
            if let Err(e) = llm_api_proxy::notification_socket::send_expected_event(tx, event_data)
            {
                tracing::warn!("Failed to broadcast expected event: {:?}", e);
            } else {
                tracing::debug!(
                    "Broadcasted expected event: tool={}, id={}, session={}",
                    event.tool_name,
                    event.id,
                    session_id
                );
            }

            event_index += 1;
        }
    }
}

/// Extract tool calls from OpenAI Chat Completions SSE data and broadcast as expected events.
fn extract_and_broadcast_openai_chat_sse_events(
    sse_data: &str,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventRequest>>,
) {
    for event in llm_api_proxy::expected_events::extract_openai_streaming_sse(sse_data, 0) {
        let event_data = ExpectedEventData::from_expected_event(&event, session_id);

        if let Err(e) = llm_api_proxy::notification_socket::send_expected_event(tx, event_data) {
            tracing::warn!(
                "Failed to broadcast expected event from OpenAI SSE: {:?}",
                e
            );
        } else {
            tracing::debug!(
                "Broadcasted expected event from OpenAI SSE: tool={}, id={}, session={}",
                event.tool_name,
                event.id,
                session_id
            );
        }
    }
}

fn openai_tool_result_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn openai_tool_result_indicates_incomplete(value: &serde_json::Value) -> bool {
    let text = openai_tool_result_text(value).to_ascii_lowercase();
    text.contains("still running after")
        || text.contains("command is still running")
        || text.contains("in_progress")
}

fn openai_tool_result_indicates_failure(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(object) => {
            if object.get("success").and_then(|success| success.as_bool()) == Some(false) {
                return true;
            }
            if object.get("status").and_then(|status| status.as_str()).is_some_and(|status| {
                matches!(
                    status.to_ascii_lowercase().as_str(),
                    "failed" | "failure" | "error"
                )
            }) {
                return true;
            }
            if object
                .get("exit_code")
                .and_then(|exit_code| exit_code.as_i64())
                .is_some_and(|exit_code| exit_code != 0)
            {
                return true;
            }
            if object
                .get("error")
                .is_some_and(|error| !error.is_null() && error.as_str() != Some(""))
            {
                return true;
            }
            object.values().any(openai_tool_result_indicates_failure)
        }
        serde_json::Value::Array(values) => values.iter().any(openai_tool_result_indicates_failure),
        serde_json::Value::String(text) => {
            let lower = text.to_ascii_lowercase();
            if let Some(rest) = lower.split("process exited with code ").nth(1) {
                let code = rest.split_whitespace().next().and_then(|code| code.parse::<i64>().ok());
                return code.is_some_and(|code| code != 0);
            }
            lower.contains("tool execution failed")
                || lower.contains("tool failed")
                || lower.contains("command failed")
        }
        _ => false,
    }
}

fn openai_chat_tool_call_details(
    tool_call: &serde_json::Value,
) -> Option<(String, String, serde_json::Value)> {
    let id = tool_call.get("id").and_then(|id| id.as_str())?.to_string();
    let function = tool_call.get("function")?;
    let name = function
        .get("name")
        .and_then(|name| name.as_str())
        .unwrap_or("unknown")
        .to_string();
    let args = match function.get("arguments") {
        Some(serde_json::Value::String(arguments)) => {
            serde_json::from_str(arguments).unwrap_or(serde_json::json!({}))
        }
        Some(arguments @ (serde_json::Value::Object(_) | serde_json::Value::Array(_))) => {
            arguments.clone()
        }
        _ => serde_json::json!({}),
    };

    Some((id, name, args))
}

fn anthropic_content_tool_use_details(
    block: &serde_json::Value,
) -> Option<(String, String, serde_json::Value)> {
    if block.get("type").and_then(|value| value.as_str()) != Some("tool_use") {
        return None;
    }
    let id = block.get("id").and_then(|id| id.as_str())?.to_string();
    let name = block
        .get("name")
        .and_then(|name| name.as_str())
        .unwrap_or("unknown")
        .to_string();
    let args = block.get("input").cloned().unwrap_or_else(|| serde_json::json!({}));
    Some((id, name, args))
}

fn collect_openai_chat_tool_calls_by_id(
    messages: &[serde_json::Value],
) -> HashMap<String, (String, serde_json::Value)> {
    let mut tool_calls_by_id = HashMap::new();
    for message in messages {
        if message.get("role").and_then(|role| role.as_str()) != Some("assistant") {
            continue;
        }

        if let Some(tool_calls) = message.get("tool_calls").and_then(|calls| calls.as_array()) {
            for (id, name, args) in tool_calls.iter().filter_map(openai_chat_tool_call_details) {
                tool_calls_by_id.insert(id, (name, args));
            }
        }

        if let Some(content) = message.get("content").and_then(|content| content.as_array()) {
            for (id, name, args) in content.iter().filter_map(anthropic_content_tool_use_details) {
                tool_calls_by_id.insert(id, (name, args));
            }
        }
    }
    tool_calls_by_id
}

fn openai_chat_user_tool_result_blocks(
    message: &serde_json::Value,
) -> Vec<(&str, &serde_json::Value)> {
    if message.get("role").and_then(|role| role.as_str()) != Some("user") {
        return Vec::new();
    }
    let Some(content) = message.get("content").and_then(|content| content.as_array()) else {
        return Vec::new();
    };

    content
        .iter()
        .filter_map(|block| {
            if block.get("type").and_then(|value| value.as_str()) != Some("tool_result") {
                return None;
            }
            let tool_use_id = block.get("tool_use_id").and_then(|value| value.as_str())?;
            let output = block.get("content").unwrap_or(block);
            Some((tool_use_id, output))
        })
        .collect()
}

fn extract_openai_chat_tool_result_events(
    payload: &serde_json::Value,
    session_id: &str,
    starting_index: usize,
) -> Vec<ExpectedEventData> {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let Some(messages) = payload.get("messages").and_then(|messages| messages.as_array()) else {
        return Vec::new();
    };

    let tool_calls_by_id = collect_openai_chat_tool_calls_by_id(messages);

    if let Some(last_message) = messages.last() {
        let user_tool_results = openai_chat_user_tool_result_blocks(last_message);
        if !user_tool_results.is_empty() {
            let mut events = Vec::new();
            for (tool_call_id, output) in user_tool_results {
                if last_message
                    .get("content")
                    .and_then(|content| content.as_array())
                    .and_then(|parts| {
                        parts.iter().rev().find(|part| {
                            part.get("type").and_then(|value| value.as_str()) == Some("tool_result")
                                && part.get("tool_use_id").and_then(|value| value.as_str())
                                    == Some(tool_call_id)
                        })
                    })
                    .and_then(|block| block.get("is_error"))
                    .and_then(|is_error| is_error.as_bool())
                    .unwrap_or(false)
                    || openai_tool_result_indicates_incomplete(output)
                    || openai_tool_result_indicates_failure(output)
                {
                    continue;
                }

                let (tool_name, args) =
                    tool_calls_by_id.get(tool_call_id).cloned().unwrap_or_else(|| {
                        (
                            "tool_result".to_string(),
                            serde_json::json!({ "output": output }),
                        )
                    });
                let event = ExpectedEvent::new(
                    tool_call_id.to_string(),
                    starting_index + events.len(),
                    tool_name,
                    args,
                    ApiFormat::OpenAi,
                );
                events.push(ExpectedEventData::from_expected_event(&event, session_id));
            }

            return events;
        }
    }

    let mut first_trailing_tool_result = messages.len();
    while first_trailing_tool_result > 0
        && messages[first_trailing_tool_result - 1]
            .get("role")
            .and_then(|role| role.as_str())
            == Some("tool")
    {
        first_trailing_tool_result -= 1;
    }
    if first_trailing_tool_result == messages.len() || first_trailing_tool_result == 0 {
        return Vec::new();
    }

    let assistant = &messages[first_trailing_tool_result - 1];
    if assistant.get("role").and_then(|role| role.as_str()) != Some("assistant") {
        return Vec::new();
    }
    let Some(tool_calls) = assistant.get("tool_calls").and_then(|calls| calls.as_array()) else {
        return Vec::new();
    };

    let assistant_tool_calls_by_id = tool_calls
        .iter()
        .filter_map(openai_chat_tool_call_details)
        .map(|(id, name, args)| (id, (name, args)))
        .collect::<HashMap<_, _>>();

    let mut events = Vec::new();
    for tool_result in &messages[first_trailing_tool_result..] {
        let Some(tool_call_id) = tool_result.get("tool_call_id").and_then(|id| id.as_str()) else {
            continue;
        };
        let Some(output) = tool_result.get("content") else {
            continue;
        };
        if openai_tool_result_indicates_incomplete(output)
            || openai_tool_result_indicates_failure(output)
        {
            continue;
        }

        let (tool_name, args) =
            assistant_tool_calls_by_id.get(tool_call_id).cloned().unwrap_or_else(|| {
                (
                    tool_result
                        .get("name")
                        .and_then(|name| name.as_str())
                        .unwrap_or("tool_result")
                        .to_string(),
                    serde_json::json!({ "output": output }),
                )
            });
        let event = ExpectedEvent::new(
            tool_call_id.to_string(),
            starting_index + events.len(),
            tool_name,
            args,
            ApiFormat::OpenAi,
        );
        events.push(ExpectedEventData::from_expected_event(&event, session_id));
    }

    events
}

fn extract_and_broadcast_openai_chat_tool_results(
    payload: &serde_json::Value,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventRequest>>,
) {
    for event_data in extract_openai_chat_tool_result_events(payload, session_id, 0) {
        if let Err(error) =
            llm_api_proxy::notification_socket::send_tool_result_event(tx, event_data)
        {
            tracing::warn!("Failed to broadcast OpenAI Chat tool result: {:?}", error);
        }
    }
}

fn extract_openai_responses_tool_result_events(
    payload: &serde_json::Value,
    session_id: &str,
    starting_index: usize,
) -> Vec<ExpectedEventData> {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let Some(input) = payload.get("input").and_then(|input| input.as_array()) else {
        return Vec::new();
    };

    let mut events = Vec::new();
    for item in input {
        let item_type = item.get("type").and_then(|value| value.as_str());
        // `function_call_output` and `custom_tool_call_output` are the
        // standard OpenAI Responses API output types. Codex 0.118+
        // additionally uses `local_shell_call_output` for its built-in
        // shell tool (exec_command); see `tool_result_ids_from_request`
        // for the matching set on the path-routing side.
        if !matches!(
            item_type,
            Some("function_call_output" | "custom_tool_call_output" | "local_shell_call_output")
        ) {
            continue;
        }

        let Some(call_id) =
            item.get("call_id").or_else(|| item.get("id")).and_then(|value| value.as_str())
        else {
            continue;
        };
        let Some(output) = item.get("output") else {
            continue;
        };
        if item.get("status").and_then(|status| status.as_str()).is_some_and(|status| {
            !matches!(
                status.to_ascii_lowercase().as_str(),
                "completed" | "complete" | "ok" | "success" | "succeeded"
            )
        }) {
            continue;
        }
        if openai_tool_result_indicates_incomplete(output)
            || openai_tool_result_indicates_failure(output)
        {
            continue;
        }

        let event = ExpectedEvent::new(
            call_id.to_string(),
            starting_index + events.len(),
            item_type.unwrap_or("function_call_output").to_string(),
            serde_json::json!({ "output": output }),
            ApiFormat::OpenAi,
        );
        events.push(ExpectedEventData::from_expected_event(&event, session_id));
    }

    events
}

fn extract_and_broadcast_openai_responses_tool_results(
    payload: &serde_json::Value,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventRequest>>,
) {
    for event_data in extract_openai_responses_tool_result_events(payload, session_id, 0) {
        if let Err(error) =
            llm_api_proxy::notification_socket::send_tool_result_event(tx, event_data)
        {
            tracing::warn!(
                "Failed to broadcast OpenAI Responses tool result: {:?}",
                error
            );
        }
    }
}

/// Extract function_call items from OpenAI Responses API SSE data.
///
/// In the Responses API streaming format, function calls appear as
/// `response.output_item.done` events with item type `function_call`.
fn extract_and_broadcast_openai_responses_sse_events(
    sse_data: &str,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventRequest>>,
) {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let mut event_index = 0u32;

    // Parse SSE events looking for response.output_item.done with function_call
    for line in sse_data.lines() {
        if !line.starts_with("data: ") {
            continue;
        }
        let data = &line[6..]; // Skip "data: " prefix
        if data == "[DONE]" {
            continue;
        }

        let Ok(event_json) = serde_json::from_str::<serde_json::Value>(data) else {
            continue;
        };

        // Check if this is a response.output_item.done event
        let event_type = event_json.get("type").and_then(|t| t.as_str());
        if event_type != Some("response.output_item.done") {
            continue;
        }

        let Some(item) = event_json.get("item") else {
            continue;
        };
        let item_type = item.get("type").and_then(|t| t.as_str());
        // Accept both function_call (standard) and custom_tool_call (Codex apply_patch)
        if !matches!(item_type, Some("function_call") | Some("custom_tool_call")) {
            continue;
        }

        // Extract function call details
        let id = item
            .get("call_id")
            .or_else(|| item.get("id"))
            .and_then(|i| i.as_str())
            .unwrap_or("unknown")
            .to_string();
        let name = item.get("name").and_then(|n| n.as_str()).unwrap_or("unknown").to_string();
        // function_call uses "arguments" (JSON string), custom_tool_call uses "input" (plain string)
        let args_str = item
            .get("arguments")
            .or_else(|| item.get("input"))
            .and_then(|a| a.as_str())
            .unwrap_or("{}");
        let args: serde_json::Value =
            serde_json::from_str(args_str).unwrap_or(serde_json::json!({"input": args_str}));

        let event = ExpectedEvent::new(id, event_index as usize, name, args, ApiFormat::OpenAi);
        maybe_broadcast_question_event(tx, session_id, &event.tool_name, &event.id, &event.args);
        let event_data = ExpectedEventData::from_expected_event(&event, session_id);

        if let Err(e) = llm_api_proxy::notification_socket::send_expected_event(tx, event_data) {
            tracing::warn!("Failed to broadcast expected event: {:?}", e);
        } else {
            tracing::debug!(
                "Broadcasted expected event from SSE: tool={}, id={}, session={}",
                event.tool_name,
                event.id,
                session_id
            );
        }

        event_index += 1;
    }
}

/// Extract function_call items from non-streaming OpenAI Responses API payload.
fn extract_and_broadcast_openai_responses_events(
    payload: &serde_json::Value,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventRequest>>,
) {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let Some(output) = payload.get("output").and_then(|o| o.as_array()) else {
        return;
    };

    let mut event_index = 0u32;
    for item in output {
        let item_type = item.get("type").and_then(|t| t.as_str());

        // Handle function_call items directly in output array
        if item_type == Some("function_call") {
            let id = item
                .get("call_id")
                .or_else(|| item.get("id"))
                .and_then(|i| i.as_str())
                .unwrap_or("unknown")
                .to_string();
            let name = item.get("name").and_then(|n| n.as_str()).unwrap_or("unknown").to_string();
            let args_str = item.get("arguments").and_then(|a| a.as_str()).unwrap_or("{}");
            let args: serde_json::Value =
                serde_json::from_str(args_str).unwrap_or(serde_json::json!({}));

            let event = ExpectedEvent::new(id, event_index as usize, name, args, ApiFormat::OpenAi);
            maybe_broadcast_question_event(
                tx,
                session_id,
                &event.tool_name,
                &event.id,
                &event.args,
            );
            let event_data = ExpectedEventData::from_expected_event(&event, session_id);

            if let Err(e) = llm_api_proxy::notification_socket::send_expected_event(tx, event_data)
            {
                tracing::warn!("Failed to broadcast expected event: {:?}", e);
            }
            event_index += 1;
        }

        // Handle tool_use inside message content array
        if item_type == Some("message") {
            if let Some(content) = item.get("content").and_then(|c| c.as_array()) {
                for block in content {
                    let block_type = block.get("type").and_then(|t| t.as_str());
                    if block_type == Some("tool_use") {
                        let id = block
                            .get("id")
                            .and_then(|i| i.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        let name = block
                            .get("name")
                            .and_then(|n| n.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        let args = block.get("input").cloned().unwrap_or(serde_json::json!({}));

                        let event = ExpectedEvent::new(
                            id,
                            event_index as usize,
                            name,
                            args,
                            ApiFormat::OpenAi,
                        );
                        maybe_broadcast_question_event(
                            tx,
                            session_id,
                            &event.tool_name,
                            &event.id,
                            &event.args,
                        );
                        let event_data = ExpectedEventData::from_expected_event(&event, session_id);

                        if let Err(e) =
                            llm_api_proxy::notification_socket::send_expected_event(tx, event_data)
                        {
                            tracing::warn!("Failed to broadcast expected event: {:?}", e);
                        }
                        event_index += 1;
                    }
                }
            }
        }
    }
}

/// Whether `tool_name` is a genuine agent-initiated question tool whose call the
/// proxy should surface upfront (the earliest signal) to the native-TUI question
/// pipe. Mirrors the registry's genuine question tools.
fn is_question_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "request_user_input"
            | "AskUserQuestion"
            | "ask_user"
            | "ask_followup_question"
            | "ask_question"
            | "ask_user_question"
            | "question"
    )
}

/// Parse a genuine question tool call (`name` + input `args`) into a
/// [`QuestionEventData`] carrying the authoritative question content the native-
/// TUI pipe parks on. Returns `None` when the tool is not a question tool or no
/// prompt can be extracted.
///
/// The supported tools share a `{ "questions": [ { prompt/question, options }, … ] }`
/// shape (Codex `request_user_input`, Claude `AskUserQuestion`, Gemini
/// `ask_user`, …); Cline's `ask_followup_question` places the fields at the top
/// level. The first question is surfaced (the native TUI renders one park at a
/// time). Options may be objects (`{ id?, label, description? }`) or bare strings
/// (Cline); both normalize to `{ id?, label, description? }`.
fn question_event_from_tool_call(
    session_id: &str,
    tool_name: &str,
    tool_use_id: &str,
    args: &serde_json::Value,
) -> Option<QuestionEventData> {
    use llm_api_proxy::notification_socket::question_kinds;

    if !is_question_tool(tool_name) {
        return None;
    }

    // The first question (top-level fields for Cline; `questions[0]` otherwise).
    let question = args
        .get("questions")
        .and_then(|q| q.as_array())
        .and_then(|a| a.first())
        .unwrap_or(args);

    let prompt = question
        .get("prompt")
        .or_else(|| question.get("question"))
        .or_else(|| question.get("header"))
        .and_then(|v| v.as_str())?
        .to_string();

    let multi_select = question
        .get("multiSelect")
        .or_else(|| question.get("multi_select"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let options_in = question.get("options").and_then(|o| o.as_array());

    let kind = match &options_in {
        Some(opts) if !opts.is_empty() => {
            if multi_select {
                question_kinds::MULTI_CHOICE
            } else {
                question_kinds::SINGLE_CHOICE
            }
        }
        _ => question_kinds::FREE_FORM,
    };

    let options: Vec<serde_json::Value> = options_in
        .map(|opts| {
            opts.iter()
                .filter_map(|opt| {
                    if let Some(label) = opt.as_str() {
                        // Cline-style bare-string option.
                        Some(serde_json::json!({ "label": label }))
                    } else {
                        let label = opt.get("label").and_then(|v| v.as_str())?;
                        let mut obj = serde_json::Map::new();
                        obj.insert("label".to_string(), serde_json::json!(label));
                        if let Some(id) = opt.get("id").and_then(|v| v.as_str()) {
                            obj.insert("id".to_string(), serde_json::json!(id));
                        }
                        if let Some(desc) = opt.get("description").and_then(|v| v.as_str()) {
                            obj.insert("description".to_string(), serde_json::json!(desc));
                        }
                        Some(serde_json::Value::Object(obj))
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let options_json = serde_json::to_vec(&serde_json::Value::Array(options)).unwrap_or_default();

    Some(QuestionEventData {
        session_id: session_id.as_bytes().to_vec(),
        tool_name: tool_name.as_bytes().to_vec(),
        tool_use_id: tool_use_id.as_bytes().to_vec(),
        kind,
        prompt: prompt.into_bytes(),
        options_json,
        received_at_ns: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0),
    })
}

/// Emit the authoritative question notification for a tool call, if it is a
/// genuine question tool. Called at every response-tool-use broadcast site so
/// the native-TUI pipe learns the question content from the proxy upfront.
fn maybe_broadcast_question_event(
    tx: &Arc<broadcast::Sender<ExpectedEventRequest>>,
    session_id: &str,
    tool_name: &str,
    tool_use_id: &str,
    args: &serde_json::Value,
) {
    if let Some(question) = question_event_from_tool_call(session_id, tool_name, tool_use_id, args)
    {
        tracing::debug!(
            tool_name,
            tool_use_id,
            "Broadcasting authoritative question content from proxy upfront signal"
        );
        if let Err(e) = llm_api_proxy::notification_socket::send_question_event(tx, question) {
            tracing::warn!("Failed to broadcast question event: {:?}", e);
        }
    }
}

/// Extract tool_use blocks from Anthropic Messages API response.
///
/// Anthropic format has content blocks in:
/// `response.content[]` where each block has `{type: "tool_use", id, name, input}`
fn extract_and_broadcast_anthropic_events(
    payload: &serde_json::Value,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventRequest>>,
) {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let Some(content) = payload.get("content").and_then(|c| c.as_array()) else {
        return;
    };

    let mut event_index = 0u32;
    for block in content {
        let block_type = block.get("type").and_then(|t| t.as_str());
        if block_type != Some("tool_use") {
            continue;
        }

        let id = block.get("id").and_then(|i| i.as_str()).unwrap_or("unknown").to_string();
        let name = block.get("name").and_then(|n| n.as_str()).unwrap_or("unknown").to_string();
        let args = block.get("input").cloned().unwrap_or(serde_json::json!({}));

        let event = ExpectedEvent::new(id, event_index as usize, name, args, ApiFormat::Anthropic);
        maybe_broadcast_question_event(tx, session_id, &event.tool_name, &event.id, &event.args);
        let event_data = ExpectedEventData::from_expected_event(&event, session_id);

        if let Err(e) = llm_api_proxy::notification_socket::send_expected_event(tx, event_data) {
            tracing::warn!("Failed to broadcast expected event: {:?}", e);
        } else {
            tracing::debug!(
                "Broadcasted expected event: tool={}, id={}, session={}",
                event.tool_name,
                event.id,
                session_id
            );
        }

        event_index += 1;
    }
}

/// Input, output and typed cache counts of one usage object, through the
/// shared normaliser (EP14) so this explicit-proxy path reports the same
/// cache fields as the transparent capture.
fn typed_usage_counts(
    dialect: ah_llm_cost::UsageDialect,
    usage: Option<&serde_json::Value>,
) -> (
    u64,
    u64,
    llm_api_proxy::notification_socket::LlmApiCallCache,
) {
    let Some(usage) = usage else {
        return (0, 0, Default::default());
    };
    let typed = ah_llm_cost::normalize_usage(
        dialect,
        usage,
        ah_domain_types::TokenUsageSource::ProxyResponse,
    );
    (
        typed.input_tokens.unwrap_or(0),
        typed.output_tokens.unwrap_or(0),
        llm_api_proxy::notification_socket::LlmApiCallCache::from_usage(&typed),
    )
}

/// Broadcast an LlmApiCall notification for an OpenAI chat completion response.
///
/// Extracts model, token counts, response summary, and tool call presence
/// from the OpenAI response payload.
fn broadcast_llm_api_call_openai(
    payload: &serde_json::Value,
    session_id: &str,
    message_count: u32,
    serving_credential_account: Option<&str>,
    tx: &Arc<broadcast::Sender<ExpectedEventRequest>>,
) {
    use llm_api_proxy::notification_socket::LlmApiCallData;

    let model = payload.get("model").and_then(|m| m.as_str()).unwrap_or("unknown").to_string();

    let usage = payload.get("usage");
    let (input_tokens, output_tokens, cache) =
        typed_usage_counts(ah_llm_cost::UsageDialect::OpenAiChatCompletions, usage);

    // Check if any choice has tool_calls
    let has_tool_calls = payload
        .get("choices")
        .and_then(|c| c.as_array())
        .map(|choices| {
            choices.iter().any(|ch| {
                ch.get("message")
                    .and_then(|m| m.get("tool_calls"))
                    .and_then(|t| t.as_array())
                    .map(|a| !a.is_empty())
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);

    // Extract response summary from first choice's message content
    let response_summary = payload
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|choices| choices.first())
        .and_then(|ch| ch.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .chars()
        .take(500)
        .collect::<String>();

    let now_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);

    let llm_call = LlmApiCallData {
        session_id: session_id.as_bytes().to_vec(),
        model: model.as_bytes().to_vec(),
        message_count,
        has_tool_calls,
        input_tokens,
        output_tokens,
        raw_usage_json: usage.and_then(|u| serde_json::to_vec(u).ok()).unwrap_or_default(),
        response_summary: response_summary.as_bytes().to_vec(),
        received_at_ns: now_ns,
        // Event-extraction path: no per-request timing/wait context here.
        request_started_at_ns: 0,
        latency_ms: 0,
        credential_wait_ms: 0,
        rate_limit_wait_ms: 0,
        // Per-request serving credentials account (PM1). Empty when the path did
        // not resolve one (no auto-switch / no session).
        serving_credential_account: serving_credential_account
            .map(|a| a.as_bytes().to_vec())
            .unwrap_or_default(),
        // The explicit-proxy path is session-scoped by the scenario session it
        // serves; the provider host is the backend it emulates, not known here.
        cache_read_tokens: cache.read,
        cache_write_tokens: cache.write,
        cache_write_5m_tokens: cache.write_5m,
        cache_write_1h_tokens: cache.write_1h,
        // HD-AREQ5: the captured exchange this call is, when there is one.
        exchange_id: llm_api_proxy::traffic_capture::claim_current_exchange_id(),
        ..Default::default()
    };

    tracing::debug!(
        "LLM API call captured: model={}, messages={}, has_tools={}, in_tokens={}, out_tokens={}, session={}",
        model,
        message_count,
        has_tool_calls,
        input_tokens,
        output_tokens,
        session_id
    );

    if let Err(error) = tx.send(ExpectedEventRequest::LlmApiCall(llm_call)) {
        tracing::warn!("Failed to broadcast OpenAI LLM API call: {:?}", error);
    }
}

/// Broadcast an LlmApiCall notification for an Anthropic messages response.
///
/// Extracts model, token counts, response summary, and tool call presence
/// from the Anthropic response payload.
fn broadcast_llm_api_call_anthropic(
    payload: &serde_json::Value,
    session_id: &str,
    message_count: u32,
    serving_credential_account: Option<&str>,
    tx: &Arc<broadcast::Sender<ExpectedEventRequest>>,
) {
    use llm_api_proxy::notification_socket::LlmApiCallData;

    let model = payload.get("model").and_then(|m| m.as_str()).unwrap_or("unknown").to_string();

    let usage = payload.get("usage");
    let (input_tokens, output_tokens, cache) =
        typed_usage_counts(ah_llm_cost::UsageDialect::AnthropicMessages, usage);

    // Check if response contains tool_use blocks
    let has_tool_calls = payload
        .get("content")
        .and_then(|c| c.as_array())
        .map(|blocks| {
            blocks.iter().any(|block| {
                block
                    .get("type")
                    .and_then(|t| t.as_str())
                    .map(|t| t == "tool_use")
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);

    // Extract response summary from text content blocks
    let response_summary = payload
        .get("content")
        .and_then(|c| c.as_array())
        .map(|blocks| {
            let mut summary = String::new();
            for block in blocks {
                if block.get("type").and_then(|t| t.as_str()) == Some("text") {
                    if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                        summary.push_str(text);
                        if summary.len() >= 500 {
                            break;
                        }
                    }
                }
            }
            summary.chars().take(500).collect::<String>()
        })
        .unwrap_or_default();

    let now_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);

    let llm_call = LlmApiCallData {
        session_id: session_id.as_bytes().to_vec(),
        model: model.as_bytes().to_vec(),
        message_count,
        has_tool_calls,
        input_tokens,
        output_tokens,
        raw_usage_json: usage.and_then(|u| serde_json::to_vec(u).ok()).unwrap_or_default(),
        response_summary: response_summary.as_bytes().to_vec(),
        received_at_ns: now_ns,
        // Event-extraction path: no per-request timing/wait context here.
        request_started_at_ns: 0,
        latency_ms: 0,
        credential_wait_ms: 0,
        rate_limit_wait_ms: 0,
        // Per-request serving credentials account (PM1).
        serving_credential_account: serving_credential_account
            .map(|a| a.as_bytes().to_vec())
            .unwrap_or_default(),
        // The explicit-proxy path is session-scoped by the scenario session it
        // serves; the provider host is the backend it emulates, not known here.
        cache_read_tokens: cache.read,
        cache_write_tokens: cache.write,
        cache_write_5m_tokens: cache.write_5m,
        cache_write_1h_tokens: cache.write_1h,
        // HD-AREQ5: the captured exchange this call is, when there is one.
        exchange_id: llm_api_proxy::traffic_capture::claim_current_exchange_id(),
        ..Default::default()
    };

    tracing::debug!(
        "LLM API call captured: model={}, messages={}, has_tools={}, in_tokens={}, out_tokens={}, session={}",
        model,
        message_count,
        has_tool_calls,
        input_tokens,
        output_tokens,
        session_id
    );

    if let Err(error) = tx.send(ExpectedEventRequest::LlmApiCall(llm_call)) {
        tracing::warn!("Failed to broadcast Anthropic LLM API call: {:?}", error);
    }
}

/// Extract tool_use blocks from Anthropic streaming SSE data.
///
/// In Anthropic streaming, tool_use blocks appear in content_block_start events
/// with the full tool_use data (id, name, input).
fn extract_and_broadcast_anthropic_sse_events(
    sse_data: &str,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventRequest>>,
) {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let mut event_index = 0u32;

    // Parse SSE events looking for content_block_start with tool_use
    for line in sse_data.lines() {
        if !line.starts_with("data: ") {
            continue;
        }
        let data = &line[6..]; // Skip "data: " prefix

        let Ok(event_json) = serde_json::from_str::<serde_json::Value>(data) else {
            continue;
        };

        // Check if this is a content_block_start event
        let event_type = event_json.get("type").and_then(|t| t.as_str());
        if event_type != Some("content_block_start") {
            continue;
        }

        let Some(content_block) = event_json.get("content_block") else {
            continue;
        };
        let block_type = content_block.get("type").and_then(|t| t.as_str());
        if block_type != Some("tool_use") {
            continue;
        }

        // Extract tool_use details
        let id = content_block
            .get("id")
            .and_then(|i| i.as_str())
            .unwrap_or("unknown")
            .to_string();
        let name = content_block
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("unknown")
            .to_string();
        let args = content_block.get("input").cloned().unwrap_or(serde_json::json!({}));

        let event = ExpectedEvent::new(id, event_index as usize, name, args, ApiFormat::Anthropic);
        let event_data = ExpectedEventData::from_expected_event(&event, session_id);

        if let Err(e) = llm_api_proxy::notification_socket::send_expected_event(tx, event_data) {
            tracing::warn!("Failed to broadcast expected event from SSE: {:?}", e);
        } else {
            tracing::debug!(
                "Broadcasted expected event from SSE: tool={}, id={}, session={}",
                event.tool_name,
                event.id,
                session_id
            );
        }

        event_index += 1;
    }
}

#[cfg(test)]
#[path = "../tests/support/session_key.rs"]
mod session_key;

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;
    use futures::{SinkExt, StreamExt};
    use std::sync::Arc;
    use tokio::sync::broadcast;
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    fn write_unit_test_log(name: &str, contents: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/llm-api-proxy/main");
        std::fs::create_dir_all(&dir).expect("create unit-test log directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before epoch")
            .as_nanos();
        let path = dir.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        std::fs::write(&path, contents).expect("write unit-test log");
        path
    }

    /// A `tracing` writer into a shared buffer, so a test can read what the
    /// handler logged.
    #[derive(Clone, Default)]
    struct CapturedLog(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for CapturedLog {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLog {
        type Writer = CapturedLog;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// MACSB-AREQ2: `--listen-fd` adopts only a listening stream socket on a
    /// loopback address, and marks it close-on-exec so the agent the wrapper
    /// starts does not inherit the listener.
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn an_inherited_listener_must_be_a_loopback_listening_socket() {
        use std::os::fd::IntoRawFd as _;
        // A descriptor without close-on-exec, as `ah` hands it down.
        let inheritable = |fd: i32| {
            // SAFETY: `fd` is a descriptor this test owns.
            let copy = unsafe { libc::dup(fd) };
            assert!(copy > 2, "dup");
            copy
        };
        let loopback = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = loopback.local_addr().unwrap();
        let fd = inheritable(loopback.into_raw_fd());
        let adopted = inherited_loopback_listener(fd).expect("a loopback listener is adopted");
        assert_eq!(adopted.local_addr().unwrap(), address);
        // SAFETY: reading the flags of a descriptor the listener owns.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert_ne!(flags & libc::FD_CLOEXEC, 0, "marked close-on-exec");
        let connected = tokio::net::TcpStream::connect(address);
        let (accepted, connected) = tokio::join!(adopted.accept(), connected);
        accepted.expect("accepts");
        connected.expect("connects");

        let wildcard = std::net::TcpListener::bind("0.0.0.0:0").expect("bind wildcard");
        let error = inherited_loopback_listener(inheritable(wildcard.into_raw_fd()))
            .expect_err("a wildcard listener is refused");
        assert!(
            error.to_string().contains("not to a loopback address"),
            "{error}"
        );

        let datagram = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind udp");
        let error = inherited_loopback_listener(inheritable(datagram.into_raw_fd()))
            .expect_err("a datagram socket is refused");
        assert!(error.to_string().contains("not a stream socket"), "{error}");

        let file = tempfile::tempfile().expect("tempfile");
        assert!(
            inherited_loopback_listener(inheritable(file.into_raw_fd())).is_err(),
            "a file is refused"
        );
        assert!(inherited_loopback_listener(1).is_err(), "stdout is refused");
    }

    /// Account Limits Dashboard AL26 (the review's security finding): a
    /// `/prepare-session` body whose fields do not parse is refused with a
    /// message that names the field and never quotes a value. serde's own
    /// message quotes the offending value, and the binding now carries the
    /// daemon's breakage outbox token, the providers their credentials. Each
    /// malformed field below holds an invented marker; neither the response
    /// nor anything logged at any level may contain it. Negative control:
    /// the refusal still names the field and is a `validation_error`.
    #[tokio::test(flavor = "current_thread")]
    async fn test_al26_prepare_session_parse_errors_never_quote_a_value() {
        const MARKER: &str = "invented-al26-outbox-token-MARKER-5e2d";
        let provider = serde_json::json!({"name": "anthropic", "base_url": "http://127.0.0.1:9", "headers": {}});
        let cases = [
            (
                "session_account_binding",
                serde_json::json!({
                    "api_key": "sk-session-al26",
                    "providers": [provider.clone()],
                    "default_provider": "anthropic",
                    "session_account_binding": {"device_id": "dev-al26", "breakage_outbox": MARKER},
                }),
            ),
            (
                "session_account_binding",
                serde_json::json!({
                    "api_key": "sk-session-al26",
                    "providers": [provider.clone()],
                    "default_provider": "anthropic",
                    "session_account_binding": {
                        "breakage_outbox": {"base_url": "http://127.0.0.1:1", "token": [MARKER]}
                    },
                }),
            ),
            (
                "providers",
                serde_json::json!({"api_key": "sk-session-al26", "providers": MARKER, "default_provider": "x"}),
            ),
            (
                "model_mappings",
                serde_json::json!({
                    "api_key": "sk-session-al26",
                    "providers": [provider.clone()],
                    "model_mappings": MARKER,
                    "default_provider": "anthropic",
                }),
            ),
            (
                "rate_limit_wait_out",
                serde_json::json!({
                    "api_key": "sk-session-al26",
                    "providers": [provider.clone()],
                    "default_provider": "anthropic",
                    "rate_limit_wait_out": MARKER,
                }),
            ),
        ];
        let proxy = Arc::new(tokio::sync::RwLock::new(
            LlmApiProxy::new(ProxyConfig::default()).await.expect("create proxy"),
        ));
        let captured = CapturedLog::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(captured.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let mut transcript = String::new();
        for (field, body) in cases {
            let axum::response::Json(answer) =
                handle_prepare_session(proxy.clone(), axum::extract::Json(body)).await;
            let text = answer.to_string();
            transcript.push_str(&text);
            transcript.push('\n');
            assert!(
                !text.contains(MARKER),
                "{field}: the response quotes the value: {text}"
            );
            assert_eq!(answer["error"]["type"], "validation_error", "{text}");
            let message = answer["error"]["message"].as_str().expect("a message");
            assert!(
                message.starts_with(&format!("Invalid {field}: ")),
                "{message}"
            );
        }
        let logged = String::from_utf8(captured.0.lock().unwrap().clone()).expect("utf-8");
        let log = write_unit_test_log(
            "prepare-session-parse-errors",
            &format!("{transcript}\n--- log ---\n{logged}"),
        );
        assert!(
            logged.contains("prepare-session"),
            "the capture saw the handler's log (see {})",
            log.display()
        );
        assert!(
            !logged.contains(MARKER),
            "the log quotes the value (see {})",
            log.display()
        );
    }

    #[test]
    fn synthetic_completions_preserve_the_requested_model() {
        let log =
            std::env::temp_dir().join(format!("synthetic-model-{}.log", uuid::Uuid::new_v4()));
        let response = synthetic_openai_chat_text_response("title", false, Some("account-model"));
        std::fs::write(&log, response.payload.to_string()).unwrap();
        assert_eq!(response.payload["model"], "account-model");
        let response = synthetic_openai_chat_text_response("title", true, Some("account-model"));
        for data in response
            .sse_data
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
        {
            if data == "[DONE]" {
                continue;
            }
            let chunk: serde_json::Value = serde_json::from_str(data).unwrap();
            assert_eq!(chunk["model"], "account-model");
        }
        let response = synthetic_openai_chat_text_response("title", false, None);
        assert_eq!(
            response.payload["model"],
            ah_domain_types::model_defaults::provider_model("openai")
        );
    }

    /// Empty `llmResponse` entries separate dialect-native rounds, but are not
    /// turns in AMP's one-request-per-turn protocol. Keep this direct test
    /// beside the converter so the grouping invariant cannot be covered only
    /// indirectly by a long loop-mode run.
    #[test]
    fn amp_scenario_groups_tools_across_empty_llm_response() {
        use std::io::Write as _;

        struct FailureLog(PathBuf);

        impl Drop for FailureLog {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    let size = std::fs::metadata(&self.0).map(|entry| entry.len()).unwrap_or(0);
                    let mut stderr = std::io::stderr().lock();
                    let _ = writeln!(stderr, "test log: {} ({} bytes)", self.0.display(), size);
                }
            }
        }

        let log = write_unit_test_log("amp-empty-response-grouping", "starting\n");
        let _failure_log = FailureLog(log.clone());
        let temp_dir = tempfile::tempdir().expect("temporary scenario directory");
        let scenario_path = temp_dir.path().join("amp-empty-response.yaml");
        std::fs::write(
            &scenario_path,
            r#"
name: amp-empty-response-grouping
server:
  mode: mock
  roles:
    apply:
      promptContains: apply
timeline:
  - role: apply
    agentToolUse:
      toolName: readFile
      toolCallId: read-1
      args:
        file_path: input.txt
      status: ok
  - role: apply
    llmResponse: []
  - role: apply
    agentEdits:
      files:
        - path: output.txt
          content: "updated"
          mode: create
          linesAdded: 1
          linesRemoved: 0
      verifyWrite: true
  - role: apply
    llmResponse:
      - assistant:
          - relativeTime: 1
            content: complete
"#,
        )
        .expect("write AMP grouping scenario");

        let roles = build_amp_scenario_roles(&scenario_path, &[]);
        let role = roles
            .iter()
            .find(|role| role.name == "apply")
            .expect("apply role should be built");
        let summary = format!(
            "roles={} turns={} tools={} text={:?}\n",
            roles.len(),
            role.turns.len(),
            role.turns.first().map_or(0, |turn| turn.tools.len()),
            role.turns.first().map(|turn| turn.text.as_str()),
        );
        std::fs::write(&log, summary).expect("write AMP grouping test log");

        assert_eq!(
            role.turns.len(),
            1,
            "empty response must not close a turn; log={log:?}"
        );
        assert_eq!(
            role.turns[0].tools.len(),
            2,
            "both tools must share one turn; log={log:?}"
        );
        assert_eq!(
            role.turns[0].text, "complete",
            "final response must close the group; log={log:?}"
        );
    }

    #[test]
    fn question_event_from_codex_request_user_input() {
        use llm_api_proxy::notification_socket::question_kinds;
        let args = serde_json::json!({
            "questions": [{
                "prompt": "Which auth method?",
                "options": [
                    { "id": "jwt", "label": "JWT (Recommended)", "description": "Stateless" },
                    { "id": "cookies", "label": "Session cookies" }
                ]
            }]
        });
        let q = question_event_from_tool_call("sess", "request_user_input", "auth_method", &args)
            .expect("question extracted");
        assert_eq!(q.prompt_str().unwrap(), "Which auth method?");
        assert_eq!(q.kind, question_kinds::SINGLE_CHOICE);
        assert_eq!(q.tool_use_id_str().unwrap(), "auth_method");
        let options: Vec<serde_json::Value> = serde_json::from_slice(&q.options_json).unwrap();
        assert_eq!(options.len(), 2);
        assert_eq!(options[0]["label"], "JWT (Recommended)");
        assert_eq!(options[0]["description"], "Stateless");
        assert_eq!(options[0]["id"], "jwt");
    }

    #[test]
    fn question_event_ignores_non_question_tools() {
        let args = serde_json::json!({ "command": "ls" });
        assert!(question_event_from_tool_call("s", "exec_command", "id", &args).is_none());
    }

    #[test]
    fn question_event_bare_string_options_and_multi_select() {
        use llm_api_proxy::notification_socket::question_kinds;
        // Cline-style top-level fields with bare-string options.
        let args = serde_json::json!({
            "question": "Pick languages",
            "multiSelect": true,
            "options": ["Rust", "TypeScript"]
        });
        let q = question_event_from_tool_call("s", "ask_followup_question", "q1", &args)
            .expect("question extracted");
        assert_eq!(q.kind, question_kinds::MULTI_CHOICE);
        let options: Vec<serde_json::Value> = serde_json::from_slice(&q.options_json).unwrap();
        assert_eq!(options[0]["label"], "Rust");
        assert_eq!(options[1]["label"], "TypeScript");
    }

    #[test]
    fn parse_mitm_routes_accepts_optional_custom_backend() {
        let routes = parse_mitm_routes(vec![
            "api.openai.com=https://api.openai.com,backend=http://127.0.0.1:18081".to_string(),
            "api.anthropic.com=https://api.anthropic.com".to_string(),
        ])
        .expect("parse routes");

        let openai = routes.get("api.openai.com").expect("openai route");
        assert_eq!(openai.upstream_base_url, "https://api.openai.com");
        assert_eq!(
            openai.custom_backend_base_url.as_deref(),
            Some("http://127.0.0.1:18081")
        );

        let anthropic = routes.get("api.anthropic.com").expect("anthropic route");
        assert_eq!(anthropic.upstream_base_url, "https://api.anthropic.com");
        assert_eq!(anthropic.custom_backend_base_url, None);
    }

    #[tokio::test]
    async fn wait_for_notification_subscriber_observes_existing_receiver() {
        let (tx, _rx) = broadcast::channel(1);

        assert!(
            wait_for_notification_subscriber(
                &tx,
                Duration::from_millis(1),
                Duration::from_millis(1),
            )
            .await,
            "existing subscribers must be detected before launching a child that can emit LLM events"
        );
    }

    #[tokio::test]
    async fn wait_for_notification_subscriber_times_out_without_receiver() {
        let (tx, rx) = broadcast::channel::<ExpectedEventRequest>(1);
        drop(rx);

        assert!(
            !wait_for_notification_subscriber(
                &tx,
                Duration::from_millis(1),
                Duration::from_millis(1),
            )
            .await,
            "standalone proxy launches should not wait forever for an optional subscriber"
        );
    }

    #[test]
    fn openai_responses_failed_event_is_strict_client_parseable() {
        let event = openai_responses_failed_event(
            "Proxy error: scenario failed".to_string(),
            Some("grok-build"),
        );

        serde_json::from_value::<async_openai::types::responses::ResponseEvent>(event.clone())
            .expect("strict Responses clients should parse proxy-generated failure events");
        assert_eq!(
            event.get("type").and_then(|value| value.as_str()),
            Some("response.failed")
        );
        assert_eq!(
            event.get("sequence_number").and_then(|value| value.as_u64()),
            Some(0)
        );
        let response = event.get("response").expect("failed event should include response");
        assert!(
            response.get("created_at").and_then(|value| value.as_i64()).is_some(),
            "response.failed must carry lifecycle response metadata"
        );
        assert_eq!(
            response.get("model").and_then(|value| value.as_str()),
            Some("grok-build")
        );
        assert_eq!(
            response
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(|value| value.as_str()),
            Some("server_error")
        );
    }

    /// HTTP Responses must preserve the namespace from Codex's declared tool
    /// catalog on every generated function-call copy. Without it, Codex 0.144
    /// reports collaboration calls such as `spawn_agent` as unsupported.
    #[tokio::test]
    async fn openai_responses_http_namespaces_declared_tool_calls() {
        use std::io::Write as _;
        use tower::ServiceExt as _;

        struct FailureLog(std::path::PathBuf);

        impl Drop for FailureLog {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    let size = std::fs::metadata(&self.0).map(|entry| entry.len()).unwrap_or(0);
                    let mut stderr = std::io::stderr().lock();
                    let _ = writeln!(stderr, "test log: {} ({} bytes)", self.0.display(), size);
                }
            }
        }

        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("resolve workspace root");
        let log_dir = workspace.join("target/test-logs/llm-api-proxy");
        std::fs::create_dir_all(&log_dir).expect("create proxy test log directory");
        let log_path = log_dir.join(format!(
            "http-responses-tool-namespace-{}.log",
            uuid::Uuid::new_v4()
        ));
        let failure_log = FailureLog(log_path.clone());

        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let scenario_path = temp_dir.path().join("codex_http_namespace.yaml");
        std::fs::write(
            &scenario_path,
            r#"
name: codex_http_namespace
server:
  mode: mock
  llmApiStyle: openai
timeline:
  - userInputs:
      - relativeTime: 0
        input: "delegate tests"
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: "I'll delegate the tests."
  - agentToolUse:
      toolName: task
      toolCallId: codex-http-spawn
      args:
        task_name: validation_tests
        message: "Create validation tests"
        fork_turns: all
"#,
        )
        .expect("write HTTP namespace scenario");

        let mut config = ProxyConfig::default();
        config.scenario.enabled = true;
        config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
        config.scenario.agent_type = Some("codex".to_string());
        let proxy = Arc::new(tokio::sync::RwLock::new(
            LlmApiProxy::new(config).await.expect("create proxy"),
        ));
        let request = serde_json::json!({
            "model": "gpt-5",
            "stream": true,
            "input": [
                {
                    "type": "additional_tools",
                    "role": "developer",
                    "tools": [{
                        "type": "namespace",
                        "name": "collaboration",
                        "tools": [{
                            "type": "function",
                            "name": "spawn_agent",
                            "parameters": {
                                "type": "object",
                                "properties": {
                                    "task_name": {"type": "string"},
                                    "message": {"type": "string"},
                                    "fork_turns": {"type": "string"}
                                },
                                "required": ["task_name", "message"],
                                "additionalProperties": false
                            }
                        }]
                    }]
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "delegate tests"}]
                }
            ]
        });

        let app = Router::new().route(
            "/responses",
            openai_responses_method_router(proxy, None, false),
        );
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .method(axum::http::Method::POST)
                    .uri("/responses")
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(request.to_string()))
                    .expect("build HTTP Responses request"),
            )
            .await
            .expect("route root HTTP Responses request");
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .expect("read HTTP Responses body");
        let body = String::from_utf8(body.to_vec()).expect("HTTP Responses body is UTF-8");
        let mut log = std::fs::File::create(&log_path).expect("create namespace test log");
        writeln!(log, "status={status}\n{body}").expect("write namespace test log");

        fn collect_spawn_namespaces(
            value: &serde_json::Value,
            namespaces: &mut Vec<Option<String>>,
        ) {
            match value {
                serde_json::Value::Object(object) => {
                    if object.get("type").and_then(serde_json::Value::as_str)
                        == Some("function_call")
                        && object.get("name").and_then(serde_json::Value::as_str)
                            == Some("spawn_agent")
                    {
                        namespaces.push(
                            object
                                .get("namespace")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string),
                        );
                    }
                    for child in object.values() {
                        collect_spawn_namespaces(child, namespaces);
                    }
                }
                serde_json::Value::Array(items) => {
                    for item in items {
                        collect_spawn_namespaces(item, namespaces);
                    }
                }
                _ => {}
            }
        }

        assert_eq!(status, axum::http::StatusCode::OK, "response body: {body}");
        let mut namespaces = Vec::new();
        for line in body
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter(|line| *line != "[DONE]")
        {
            let event: serde_json::Value =
                serde_json::from_str(line).expect("SSE data line should be JSON");
            collect_spawn_namespaces(&event, &mut namespaces);
        }
        assert!(
            namespaces.len() >= 2,
            "expected output-item and completed-response function-call copies: {body}"
        );
        assert!(
            namespaces.iter().all(|namespace| namespace.as_deref() == Some("collaboration")),
            "every spawn_agent copy must carry the collaboration namespace: {namespaces:?}\n{body}"
        );

        drop(failure_log);
    }

    /// Custom Codex tools use plain-string input, but still carry the catalog's
    /// namespace. Preserve it on every JSON/SSE copy without adding a namespace
    /// to flat catalogs or rewriting already attributed calls.
    #[test]
    fn test_openai_responses_custom_tool_namespaces_all_copies() {
        use std::io::Write as _;

        let log_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/llm-api-proxy");
        std::fs::create_dir_all(&log_dir).expect("create namespace log directory");
        let log_path = log_dir.join(format!(
            "custom-tool-namespaces-{}.log",
            uuid::Uuid::new_v4()
        ));
        let mut log = std::fs::File::create(&log_path).expect("create namespace log");
        for namespaced in [false, true] {
            let tools = serde_json::json!([
                {"type": "custom", "name": "exec"},
                {"type": "function", "name": "shell_command"}
            ]);
            let request = if namespaced {
                serde_json::json!({"input": [{"type": "additional_tools", "role": "developer", "tools": [{"type": "namespace", "name": "functions", "tools": tools}]}]})
            } else {
                serde_json::json!({"tools": tools})
            };
            let namespaces = openai_responses_declared_tool_namespaces(&request)
                .expect("declared catalog, including an explicitly flat one");
            let input = "text(await tools.exec_command({\"cmd\":\"printf marker\"}));";
            let custom = serde_json::json!({"type": "custom_tool_call", "name": "exec", "call_id": "custom-id", "input": input});
            let function = serde_json::json!({"type": "function_call", "name": "shell_command", "call_id": "function-id", "arguments": "{}"});
            let preserved = serde_json::json!({"type": "custom_tool_call", "name": "exec", "namespace": "already-attributed", "input": input});
            let payload = serde_json::json!({"output": [custom.clone(), function, preserved]});
            let events = [
                serde_json::json!({"type": "response.output_item.added", "item": custom.clone()}),
                serde_json::json!({"type": "response.output_item.done", "item": custom}),
                serde_json::json!({"type": "response.completed", "response": payload.clone()}),
            ];
            let sse = events.iter().map(|event| format!("data: {event}\n\n")).collect::<String>();
            let mut response = ProxyResponse::with_defaults(
                200,
                payload,
                std::collections::HashMap::new(),
                Some(sse),
            );
            apply_openai_responses_tool_namespaces_to_response(&mut response, &namespaces);
            writeln!(
                log,
                "namespaced={namespaced}\npayload={}\nsse={}",
                response.payload,
                response.sse_data.as_deref().expect("SSE retained")
            )
            .expect("record namespace evidence");
            log.flush().expect("flush namespace evidence");
            let hint = format!(
                "test log: {} ({} bytes)",
                log_path.display(),
                log.metadata().expect("log metadata").len()
            );
            let expected_namespace = namespaced.then_some("functions");
            let assert_custom = |item: &serde_json::Value| {
                assert_eq!(item["type"], "custom_tool_call", "{hint}");
                assert_eq!(
                    item["input"], input,
                    "plain source must be preserved; {hint}"
                );
                assert!(
                    item.get("arguments").is_none(),
                    "custom input is not JSON function arguments; {hint}"
                );
                assert_eq!(
                    item.get("namespace").and_then(serde_json::Value::as_str),
                    expected_namespace,
                    "{hint}"
                );
            };
            assert_custom(&response.payload["output"][0]);
            assert_eq!(
                response.payload["output"][1]
                    .get("namespace")
                    .and_then(serde_json::Value::as_str),
                expected_namespace,
                "legacy functions remain correct; {hint}"
            );
            assert_eq!(
                response.payload["output"][2]["namespace"], "already-attributed",
                "{hint}"
            );
            let output_events = response
                .sse_data
                .as_ref()
                .expect("SSE retained")
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .map(|line| {
                    serde_json::from_str::<serde_json::Value>(line).expect("valid SSE JSON")
                })
                .collect::<Vec<_>>();
            assert_eq!(output_events.len(), 3, "all events preserved; {hint}");
            assert_custom(&output_events[0]["item"]);
            assert_custom(&output_events[1]["item"]);
            assert_custom(&output_events[2]["response"]["output"][0]);
        }
    }

    #[derive(Debug, Default)]
    struct WsResponsesTurn {
        response_id: Option<String>,
        text_done: Vec<String>,
        function_calls: Vec<(String, String, Option<String>)>,
        completed_output_len: usize,
    }

    async fn send_ws_response_create(
        socket: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        frame: serde_json::Value,
    ) -> WsResponsesTurn {
        socket
            .send(WsMessage::Text(frame.to_string()))
            .await
            .expect("send response.create frame");

        let mut turn = WsResponsesTurn::default();
        loop {
            let message = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
                .await
                .expect("websocket response event")
                .expect("websocket stream should stay open")
                .expect("websocket frame should be ok");
            let WsMessage::Text(text) = message else {
                continue;
            };
            let payload: serde_json::Value =
                serde_json::from_str(&text).expect("websocket event should be JSON");
            match payload.get("type").and_then(|value| value.as_str()) {
                Some("response.output_text.done") => {
                    if let Some(text) = payload.get("text").and_then(|value| value.as_str()) {
                        turn.text_done.push(text.to_string());
                    }
                }
                Some("response.output_item.done") => {
                    let Some(item) = payload.get("item") else {
                        continue;
                    };
                    if item.get("type").and_then(|value| value.as_str()) == Some("function_call") {
                        let call_id = item
                            .get("call_id")
                            .and_then(|value| value.as_str())
                            .expect("function call should include call_id")
                            .to_string();
                        let name = item
                            .get("name")
                            .and_then(|value| value.as_str())
                            .expect("function call should include name")
                            .to_string();
                        let namespace = item
                            .get("namespace")
                            .and_then(|value| value.as_str())
                            .map(str::to_string);
                        turn.function_calls.push((call_id, name, namespace));
                    }
                }
                Some("response.completed") => {
                    let response =
                        payload.get("response").expect("completed event should include response");
                    turn.response_id =
                        response.get("id").and_then(|value| value.as_str()).map(str::to_string);
                    turn.completed_output_len = response
                        .get("output")
                        .and_then(|value| value.as_array())
                        .map(Vec::len)
                        .unwrap_or(0);
                    return turn;
                }
                Some("response.failed") | Some("response.error") | Some("error") => {
                    panic!("unexpected websocket error event: {payload}");
                }
                _ => {}
            }
        }
    }

    async fn start_responses_ws_test_server(
        scenario_path: &std::path::Path,
        strict_tools_validation: bool,
        agent_requests_dir: Option<&std::path::Path>,
    ) -> SocketAddr {
        let mut config = ProxyConfig::default();
        config.scenario.enabled = true;
        config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
        config.scenario.agent_type = Some("codex".to_string());
        config.scenario.strict_tools_validation = strict_tools_validation;
        config.scenario.agent_requests_dir = agent_requests_dir.map(std::path::Path::to_path_buf);

        let proxy = Arc::new(tokio::sync::RwLock::new(
            LlmApiProxy::new(config).await.expect("create proxy"),
        ));
        let proxy_for_ws = proxy.clone();
        let app = Router::new().route(
            "/v1/responses",
            get(
                move |headers: HeaderMap, ws: axum::extract::WebSocketUpgrade| {
                    let request_headers = extract_session_headers_for_proxy(&headers);
                    let role_headers = responses_websocket_role_headers(&headers);
                    let proxy = proxy_for_ws.clone();
                    async move {
                        ws.on_upgrade(move |socket| {
                            handle_openai_responses_websocket(
                                proxy,
                                socket,
                                request_headers,
                                role_headers,
                                None,
                                None,
                            )
                        })
                    }
                },
            ),
        );

        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind test server");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve websocket test app");
        });
        addr
    }

    /// The session key the gated base-URL WebSocket tests send.
    const GATED_WS_KEY: &str = "sk-ws-spend-gate";

    /// A scenario of one served turn per entry of `texts`, each carrying the
    /// same usage: 100,000 uncached input and 20,000 output tokens.
    fn gated_ws_scenario(texts: &[&str]) -> String {
        let mut yaml = String::from("name: ws-gated\ntimeline:\n");
        for text in texts {
            yaml.push_str(&format!(
                "  - llmResponse:\n      - assistant:\n          - relativeTime: 0\n            content: '{text}'\n      - usage:\n          inputTokens: 100000\n          outputTokens: 20000\n"
            ));
        }
        yaml
    }

    /// A ledger and a spend gate capping the implementer role's per-branch spend
    /// at `cap` microdollars. The database is returned so it outlives the gate.
    async fn gated_ws_spend_gate(
        dir: &std::path::Path,
        cap: u64,
    ) -> (ah_local_db::Database, ah_spend_gate::SpendGate) {
        let database = ah_local_db::Database::open_sqlite_path(
            &dir.join("daemon.sqlite"),
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("the spend ledger opens and migrates");
        let gate = ah_spend_gate::SpendGate::new(
            database.pool().clone(),
            Arc::new(ah_llm_cost::PriceTable::builtin().expect("the built-in price table")),
            ah_llm_cost::SpendEnforcerPolicy::default(),
            vec![ah_llm_cost::SpendLimit {
                scope_kind: ah_domain_types::spend::SpendScopeKind::Role,
                scope_id: "implementer".to_string(),
                window: ah_domain_types::spend::SpendWindowKind::PerBranch,
                usd_microdollars: Some(cap),
                tokens: None,
                soft_warn_percent: 80,
                hard_limit_percent: 100,
            }],
            ah_local_db::SpendTurnScopes {
                org_id: "org-ws-gate".to_string(),
                team_id: None,
                campaign_id: None,
                session_id: "ses-ws-gate".to_string(),
                role: "implementer".to_string(),
            },
        );
        (database, gate)
    }

    /// The base-URL WebSocket route of [`start_responses_ws_test_server`] with
    /// `gate` installed for [`GATED_WS_KEY`], the key a client sends in its
    /// `authorization` header on the upgrade.
    async fn start_gated_responses_ws_test_server(
        scenario_path: &std::path::Path,
        gate: ah_spend_gate::SpendGate,
    ) -> SocketAddr {
        let mut config = ProxyConfig::default();
        config.scenario.enabled = true;
        config.scenario.scenario_file = Some(scenario_path.to_string_lossy().to_string());
        config.scenario.agent_type = Some("codex".to_string());
        let proxy = Arc::new(tokio::sync::RwLock::new(
            LlmApiProxy::new(config).await.expect("create proxy"),
        ));
        proxy.read().await.install_session_spend_gate(GATED_WS_KEY, Some(gate)).await;
        let proxy_for_ws = proxy.clone();
        let app = Router::new().route(
            "/v1/responses",
            get(
                move |headers: HeaderMap, ws: axum::extract::WebSocketUpgrade| {
                    let request_headers = extract_session_headers_for_proxy(&headers);
                    let role_headers = responses_websocket_role_headers(&headers);
                    let proxy = proxy_for_ws.clone();
                    async move {
                        ws.on_upgrade(move |socket| {
                            handle_openai_responses_websocket(
                                proxy,
                                socket,
                                request_headers,
                                role_headers,
                                None,
                                None,
                            )
                        })
                    }
                },
            ),
        );
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind test server");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve gated websocket test app");
        });
        addr
    }

    /// Upgrade `/v1/responses` on `addr` as the session [`GATED_WS_KEY`].
    async fn gated_ws_connect(
        addr: SocketAddr,
    ) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>
    {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut request = format!("ws://{addr}/v1/responses")
            .into_client_request()
            .expect("websocket request");
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {GATED_WS_KEY}").parse().expect("authorization header"),
        );
        let (socket, _) =
            tokio_tungstenite::connect_async(request).await.expect("connect websocket");
        socket
    }

    /// Send one `response.create` for the implementer's model and return every
    /// frame the server sends back for it, up to and including its terminal
    /// `response.completed` or `error` frame.
    async fn gated_ws_turn(
        socket: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        request_id: &str,
    ) -> Vec<serde_json::Value> {
        let create = serde_json::json!({
            "type": "response.create",
            "model": "claude-sonnet-5-5",
            "input": [{"role": "user", "content": [{"type": "input_text", "text": request_id}]}],
        });
        socket
            .send(WsMessage::Text(create.to_string()))
            .await
            .expect("send response.create frame");
        let mut frames = Vec::new();
        loop {
            let message = tokio::time::timeout(std::time::Duration::from_secs(10), socket.next())
                .await
                .expect("the turn answers within ten seconds")
                .expect("the websocket stays open until the turn ends")
                .expect("websocket frame should be ok");
            let WsMessage::Text(text) = message else {
                continue;
            };
            let payload: serde_json::Value =
                serde_json::from_str(&text).expect("websocket event should be JSON");
            let terminal = matches!(
                payload.get("type").and_then(|value| value.as_str()),
                Some("response.completed") | Some("error")
            );
            frames.push(payload);
            if terminal {
                return frames;
            }
        }
    }

    /// Spend Circuit-Breakers M3, Deliverable 2 on the base-URL WebSocket
    /// (`handle_openai_responses_websocket`): a turn that crosses 100% of its
    /// cap streams every frame to `response.completed`, and the next
    /// `response.create` is answered with one wrapped 429 `error` frame, with no
    /// turn served by the provider.
    #[tokio::test(flavor = "multi_thread")]
    async fn responses_ws_turn_over_the_cap_streams_then_next_turn_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let scenario_path = temp.path().join("scenario.yaml");
        std::fs::write(&scenario_path, gated_ws_scenario(&["done", "never served"]))
            .expect("write scenario");
        // 10,000 microdollars: the 400,000-microdollar turn crosses it many times over.
        let (_database, gate) = gated_ws_spend_gate(temp.path(), 10_000).await;
        let addr = start_gated_responses_ws_test_server(&scenario_path, gate).await;
        let mut socket = gated_ws_connect(addr).await;

        let first = gated_ws_turn(&mut socket, "ws-gated-1").await;
        assert_eq!(
            first.last().and_then(|f| f.get("type")).and_then(|t| t.as_str()),
            Some("response.completed"),
            "the admitted turn streams to response.completed: {first:?}"
        );

        let second = gated_ws_turn(&mut socket, "ws-gated-2").await;
        assert_eq!(
            second.len(),
            1,
            "the refused turn is one error frame: {second:?}"
        );
        assert_eq!(second[0]["type"], "error");
        assert_eq!(second[0]["status"], 429, "wrapped 429: {}", second[0]);
        assert_eq!(
            second[0]["error"]["type"], "budget_circuit_breaker_tripped",
            "structured error: {}",
            second[0]
        );
    }

    /// Negative control: under the cap both turns stream to completion.
    #[tokio::test(flavor = "multi_thread")]
    async fn responses_ws_turn_under_the_cap_is_admitted_twice() {
        let temp = tempfile::tempdir().expect("tempdir");
        let scenario_path = temp.path().join("scenario.yaml");
        std::fs::write(&scenario_path, gated_ws_scenario(&["done", "again"]))
            .expect("write scenario");
        let (_database, gate) = gated_ws_spend_gate(temp.path(), 10_000_000).await;
        let addr = start_gated_responses_ws_test_server(&scenario_path, gate).await;
        let mut socket = gated_ws_connect(addr).await;
        for request_id in ["ws-wide-1", "ws-wide-2"] {
            let frames = gated_ws_turn(&mut socket, request_id).await;
            assert_eq!(
                frames.last().and_then(|f| f.get("type")).and_then(|t| t.as_str()),
                Some("response.completed"),
                "{request_id} is admitted and completes: {frames:?}"
            );
        }
    }

    /// The provider key the live WebSocket test proxy holds; a turn that
    /// carries it upstream spent the proxy's own key.
    const WS_PROXY_PROVIDER_KEY: &str = "invented-ws-proxy-provider-key";
    /// The session's own upstream credential.
    const WS_SESSION_CREDENTIAL: &str = "invented-ws-session-credential";
    /// The key the client opens the WebSocket with: a prepared session's,
    /// generated for each test process.
    static WS_SESSION_KEY: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(crate::session_key::fresh_session_key);

    /// A stand-in for the OpenAI Responses upstream: it records the
    /// credential headers of every request it receives and answers each with
    /// a minimal completed Responses stream. Justification: the test must see
    /// exactly which credential each WebSocket turn carried upstream, which a
    /// real provider does not report, and must never reach a real provider.
    async fn start_recording_responses_upstream() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let received = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let recorder = received.clone();
        let app = Router::new().fallback(move |headers: HeaderMap| {
            let recorder = recorder.clone();
            async move {
                let credentials = headers
                    .iter()
                    .filter(|(name, _)| {
                        let name = name.as_str();
                        name == "authorization" || name == "x-api-key" || name == "api-key"
                    })
                    .map(|(name, value)| {
                        format!("{name}: {}", String::from_utf8_lossy(value.as_bytes()))
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                recorder.lock().expect("recorder").push(credentials);
                let response = serde_json::json!({
                    "id": "resp_ws_turn",
                    "object": "response",
                    "status": "completed",
                    "model": "gpt-5.5",
                    "output": [],
                    "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
                });
                let body = format!(
                    "event: response.created\ndata: {}\n\nevent: response.completed\ndata: {}\n\n",
                    serde_json::json!({"type": "response.created", "response": response}),
                    serde_json::json!({"type": "response.completed", "response": response}),
                );
                ([("content-type", "text/event-stream")], body)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind upstream");
        let addr = listener.local_addr().expect("upstream addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve recording upstream");
        });
        (format!("http://{addr}/v1"), received)
    }

    /// Every frame of one turn, up to its terminal frame, the server's close
    /// or the end of the stream (a refused turn may end any of those ways).
    async fn ws_turn_frames(
        socket: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        request_id: &str,
    ) -> Vec<serde_json::Value> {
        let create = serde_json::json!({
            "type": "response.create",
            "model": "gpt-5.5",
            "input": [{"role": "user", "content": [{"type": "input_text", "text": request_id}]}],
        });
        if socket.send(WsMessage::Text(create.to_string())).await.is_err() {
            return Vec::new();
        }
        let mut frames = Vec::new();
        loop {
            let next = tokio::time::timeout(std::time::Duration::from_secs(15), socket.next())
                .await
                .expect("the turn ends within fifteen seconds");
            let Some(Ok(message)) = next else {
                return frames;
            };
            let WsMessage::Text(text) = message else {
                if matches!(message, WsMessage::Close(_)) {
                    return frames;
                }
                continue;
            };
            let payload: serde_json::Value =
                serde_json::from_str(&text).expect("websocket event should be JSON");
            let terminal = matches!(
                payload.get("type").and_then(|value| value.as_str()),
                Some("response.completed") | Some("response.failed") | Some("error")
            );
            frames.push(payload);
            if terminal {
                return frames;
            }
        }
    }

    /// A WebSocket opened with a prepared session's key stays that
    /// session's: once the session ends, the next turn on the open
    /// connection is refused, and never served with the proxy's own provider
    /// key instead.
    #[tokio::test(flavor = "multi_thread")]
    async fn responses_ws_turns_stop_when_their_session_ends() {
        let (upstream, received) = start_recording_responses_upstream().await;
        let mut config = ProxyConfig::default();
        config.scenario.enabled = false;
        config.routing.default_provider = "openai".to_string();
        let openai = config.providers.get_mut("openai").expect("the default openai provider");
        openai.base_url = upstream.clone();
        openai.api_key = Some(WS_PROXY_PROVIDER_KEY.to_string());
        let proxy = Arc::new(tokio::sync::RwLock::new(
            LlmApiProxy::new(config).await.expect("create proxy"),
        ));
        proxy
            .read()
            .await
            .prepare_session(
                WS_SESSION_KEY.to_string(),
                vec![llm_api_proxy::proxy::ProviderDefinition {
                    name: "openai".to_string(),
                    base_url: upstream,
                    headers: std::collections::HashMap::from([(
                        "authorization".to_string(),
                        format!("Bearer {WS_SESSION_CREDENTIAL}"),
                    )]),
                    auth_mode: Default::default(),
                    cloaking: false,
                    browser_backend: None,
                }],
                vec![],
                "openai".to_string(),
            )
            .await
            .expect("prepare the session");

        let app = Router::new().route(
            "/v1/responses",
            openai_responses_method_router(proxy.clone(), None, false),
        );
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind test server");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve websocket test app");
        });
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut upgrade = format!("ws://{addr}/v1/responses")
            .into_client_request()
            .expect("websocket request");
        upgrade.headers_mut().insert(
            "authorization",
            format!("Bearer {}", *WS_SESSION_KEY).parse().expect("authorization header"),
        );
        let (mut socket, _) =
            tokio_tungstenite::connect_async(upgrade).await.expect("connect websocket");

        let first = ws_turn_frames(&mut socket, "ws-session-1").await;
        let after_first = received.lock().expect("recorder").clone();
        let log = write_unit_test_log(
            "responses_ws_turns_stop_when_their_session_ends",
            &format!("first turn: {first:?}\nupstream after the first turn: {after_first:?}\n"),
        );
        assert!(
            after_first.len() == 1 && after_first[0].contains(WS_SESSION_CREDENTIAL),
            "the first turn reaches the upstream with the session's own credential (log: {})",
            log.display()
        );

        proxy.read().await.end_session(&WS_SESSION_KEY).await.expect("end the session");
        let second = ws_turn_frames(&mut socket, "ws-session-2").await;
        let upstream_requests = received.lock().expect("recorder").clone();
        let log = write_unit_test_log(
            "responses_ws_turns_stop_when_their_session_ends",
            &format!("second turn: {second:?}\nupstream: {upstream_requests:?}\n"),
        );
        assert!(
            !upstream_requests
                .iter()
                .any(|credentials| credentials.contains(WS_PROXY_PROVIDER_KEY)),
            "no turn spends the proxy's own provider key (log: {})",
            log.display()
        );
        assert_eq!(
            upstream_requests.len(),
            1,
            "the turn after the session ended reaches no upstream (log: {})",
            log.display()
        );
        assert_eq!(
            second.last().and_then(|frame| frame["error"]["code"].as_str()),
            Some("session_ended"),
            "the refused turn says why (log: {})",
            log.display()
        );
    }

    /// A live proxy whose default provider and whose prepared session
    /// [`WS_SESSION_KEY`] both point at `upstream`: the session with
    /// [`WS_SESSION_CREDENTIAL`], the proxy itself with
    /// [`WS_PROXY_PROVIDER_KEY`].
    async fn live_proxy_with_session(upstream: &str) -> Arc<tokio::sync::RwLock<LlmApiProxy>> {
        live_proxy_with_session_lifetime(
            upstream,
            llm_api_proxy::config::DEFAULT_SESSION_MAX_LIFETIME_SECONDS,
        )
        .await
    }

    /// [`live_proxy_with_session`] whose sessions live at most
    /// `max_lifetime_seconds`.
    async fn live_proxy_with_session_lifetime(
        upstream: &str,
        max_lifetime_seconds: u64,
    ) -> Arc<tokio::sync::RwLock<LlmApiProxy>> {
        let mut config = ProxyConfig::default();
        config.server.session_max_lifetime_seconds = max_lifetime_seconds;
        config.scenario.enabled = false;
        config.routing.default_provider = "openai".to_string();
        let openai = config.providers.get_mut("openai").expect("the default openai provider");
        openai.base_url = upstream.to_string();
        openai.api_key = Some(WS_PROXY_PROVIDER_KEY.to_string());
        let proxy = Arc::new(tokio::sync::RwLock::new(
            LlmApiProxy::new(config).await.expect("create proxy"),
        ));
        proxy
            .read()
            .await
            .prepare_session(
                WS_SESSION_KEY.to_string(),
                vec![llm_api_proxy::proxy::ProviderDefinition {
                    name: "openai".to_string(),
                    base_url: upstream.to_string(),
                    headers: std::collections::HashMap::from([(
                        "authorization".to_string(),
                        format!("Bearer {WS_SESSION_CREDENTIAL}"),
                    )]),
                    auth_mode: Default::default(),
                    cloaking: false,
                    browser_backend: None,
                }],
                vec![],
                "openai".to_string(),
            )
            .await
            .expect("prepare the session");
        proxy
    }

    /// Whether any request the recording upstream received carried the
    /// proxy's own provider key.
    fn spent_proxy_key(received: &std::sync::Mutex<Vec<String>>) -> bool {
        received
            .lock()
            .expect("recorder")
            .iter()
            .any(|credentials| credentials.contains(WS_PROXY_PROVIDER_KEY))
    }

    /// Each round of a multi-round Cursor turn is routed by its session's
    /// key: once the session has ended, the next round is refused and never
    /// served with the proxy's own provider key.
    #[tokio::test(flavor = "multi_thread")]
    async fn cursor_rounds_stop_when_their_session_ends() {
        let (upstream, received) = start_recording_responses_upstream().await;
        let proxy = live_proxy_with_session(&upstream).await;
        let state = CursorMockState::new(proxy.clone(), None);
        let headers = HashMap::from([(
            "authorization".to_string(),
            format!("Bearer {}", *WS_SESSION_KEY),
        )]);
        let payload = serde_json::json!({
            "model": "gpt-5.5",
            "messages": [{"role": "user", "content": "round"}],
        });
        let _ = cursor_proxy_openai_request(&state, headers.clone(), payload.clone()).await;
        let first = received.lock().expect("recorder").clone();
        assert!(
            first.len() == 1 && first[0].contains(WS_SESSION_CREDENTIAL),
            "the first round reaches the upstream with the session's credential: {first:?}"
        );
        proxy.read().await.end_session(&WS_SESSION_KEY).await.expect("end the session");
        let second = cursor_proxy_openai_request(&state, headers, payload).await;
        let log = write_unit_test_log(
            "cursor_rounds_stop_when_their_session_ends",
            &format!(
                "second round: {:?}\nupstream: {:?}\n",
                second.as_ref().err(),
                received.lock().expect("recorder")
            ),
        );
        assert!(
            !spent_proxy_key(&received),
            "no round spends the proxy's key (log: {})",
            log.display()
        );
        assert_eq!(
            received.lock().expect("recorder").len(),
            1,
            "the second round reaches no upstream (log: {})",
            log.display()
        );
        assert!(
            second.is_err(),
            "the second round is refused (log: {})",
            log.display()
        );
    }

    /// A request admitted by a prepared session's key whose body arrives
    /// after the session ended is refused, never served with the proxy's own
    /// provider key.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_slow_body_admitted_by_a_session_key_is_refused_once_the_session_ends() {
        use sha2::Digest as _;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let (upstream, received) = start_recording_responses_upstream().await;
        let proxy = live_proxy_with_session(&upstream).await;
        let client_digest = hex::encode(sha2::Sha256::digest(b"ahcl_unit_client_token_slow_body"));
        let gate = llm_api_proxy::client_auth::ClientGate {
            auth: Arc::new(llm_api_proxy::client_auth::ClientAuth::from_digests([(
                client_digest,
                "ci",
            )])),
            proxy: proxy.clone(),
        };
        let app = Router::new()
            .route(
                "/v1/responses",
                openai_responses_method_router(proxy.clone(), None, false),
            )
            .layer(axum::middleware::from_fn_with_state(
                gate,
                llm_api_proxy::client_auth::require_client_credential,
            ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .expect("serve");
        });
        let body = serde_json::json!({"model": "gpt-5.5", "input": "slow body"}).to_string();
        let (head, tail) = body.split_at(body.len() / 2);
        let mut tcp = tokio::net::TcpStream::connect(addr).await.expect("connect");
        tcp.write_all(
            format!(
                "POST /v1/responses HTTP/1.1\r\nhost: proxy\r\nauthorization: Bearer {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{head}",
                *WS_SESSION_KEY,
                body.len()
            )
            .as_bytes(),
        )
        .await
        .expect("send the head and half the body");
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        proxy.read().await.end_session(&WS_SESSION_KEY).await.expect("end the session");
        tcp.write_all(tail.as_bytes()).await.expect("send the rest of the body");
        let mut response = Vec::new();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            tcp.read_to_end(&mut response),
        )
        .await;
        let log = write_unit_test_log(
            "a_slow_body_admitted_by_a_session_key_is_refused_once_the_session_ends",
            &format!(
                "response: {}\nupstream: {:?}\n",
                String::from_utf8_lossy(&response),
                received.lock().expect("recorder")
            ),
        );
        let answer = String::from_utf8_lossy(&response);
        // Anti-vacuity: the gate admitted the request by its session key at
        // its headers; the refusal is the routing's, after the body arrived.
        assert!(
            !answer.contains("client_token_invalid") && answer.contains("ended or expired"),
            "the request passed the gate and its routing refused it (log: {})",
            log.display()
        );
        assert!(
            !spent_proxy_key(&received),
            "the request does not spend the proxy's key (log: {})",
            log.display()
        );
        assert!(
            received.lock().expect("recorder").is_empty(),
            "nothing reaches the upstream (log: {})",
            log.display()
        );
    }

    /// The upgrade of a Responses WebSocket that names a session which has
    /// ended is itself refused `401`, before any switch of protocols and
    /// before anything is routed.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_responses_ws_upgrade_for_an_ended_session_is_refused_401() {
        let (upstream, received) = start_recording_responses_upstream().await;
        let proxy = live_proxy_with_session(&upstream).await;
        proxy.read().await.end_session(&WS_SESSION_KEY).await.expect("end the session");
        let app = Router::new().route(
            "/v1/responses",
            openai_responses_method_router(proxy.clone(), None, false),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut upgrade = format!("ws://{addr}/v1/responses")
            .into_client_request()
            .expect("websocket request");
        upgrade.headers_mut().insert(
            "authorization",
            format!("Bearer {}", *WS_SESSION_KEY).parse().expect("authorization header"),
        );
        let outcome = tokio_tungstenite::connect_async(upgrade).await;
        let status = match &outcome {
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                Some(response.status().as_u16())
            }
            _ => None,
        };
        let mut frames = Vec::new();
        if let Ok((mut socket, _)) = outcome {
            frames = ws_turn_frames(&mut socket, "ws-after-end").await;
        }
        let log = write_unit_test_log(
            "a_responses_ws_upgrade_for_an_ended_session_is_refused_401",
            &format!(
                "upgrade status: {status:?}\nframes: {frames:?}\nupstream: {:?}\n",
                received.lock().expect("recorder")
            ),
        );
        assert_eq!(
            status,
            Some(401),
            "the upgrade is refused 401, not switched (log: {})",
            log.display()
        );
        assert!(
            !spent_proxy_key(&received),
            "nothing spends the proxy's key (log: {})",
            log.display()
        );
        assert!(
            received.lock().expect("recorder").is_empty(),
            "nothing reaches the upstream (log: {})",
            log.display()
        );
    }

    /// `/v1/responses` opens its WebSocket over HTTP/1.1 only. There it stays
    /// open for longer than the listener's idle time. Over HTTP/2 the server
    /// does not offer one (`SETTINGS_ENABLE_CONNECT_PROTOCOL`, RFC 8441,
    /// section 3, <https://www.rfc-editor.org/rfc/rfc8441#section-3>), and
    /// the route opens no tunnel. A build that offers it needs more than this
    /// test changed: the route's handler must then keep the request's
    /// [`llm_api_proxy::listener_bounds::HeldRequest`] while its WebSocket is
    /// open.
    #[tokio::test(flavor = "multi_thread")]
    async fn responses_websockets_are_offered_over_http1_only() {
        use llm_api_proxy::listener_bounds::{self, ForwardingLimits};
        use std::time::Duration;
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let (upstream, _received) = start_recording_responses_upstream().await;
        let proxy = live_proxy_with_session(&upstream).await;
        let app = Router::new()
            .route(
                "/v1/responses",
                openai_responses_method_router(proxy.clone(), None, false),
            )
            .layer(axum::middleware::from_fn(listener_bounds::admit_request));
        let limits = ForwardingLimits {
            idle_timeout: Duration::from_secs(1),
            ..ForwardingLimits::default()
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            listener_bounds::serve(listener, app, limits).await.expect("serve");
        });

        // The control: over HTTP/1.1 the same route opens one and serves it.
        let mut upgrade = format!("ws://{addr}/v1/responses")
            .into_client_request()
            .expect("websocket request");
        upgrade.headers_mut().insert(
            "authorization",
            format!("Bearer {}", *WS_SESSION_KEY).parse().expect("authorization header"),
        );
        let (mut socket, _) =
            tokio_tungstenite::connect_async(upgrade).await.expect("connect websocket");
        tokio::time::sleep(limits.idle_timeout * 3).await;
        let frames = ws_turn_frames(&mut socket, "ws-after-the-idle-time").await;

        let tcp = tokio::net::TcpStream::connect(addr).await.expect("connect");
        let (requests, connection) = h2::client::handshake(tcp).await.expect("HTTP/2 handshake");
        tokio::spawn(async move {
            // It ends with the test; how is not asked.
            let _ = connection.await;
        });
        let status_of = |method: &'static str, uri: &'static str| {
            let requests = requests.clone();
            async move {
                let request = axum::http::Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("sec-websocket-version", "13")
                    .header("authorization", format!("Bearer {}", *WS_SESSION_KEY))
                    .body(())
                    .expect("request");
                let mut requests = requests.ready().await.expect("ready");
                let (response, _) = requests.send_request(request, true).expect("send");
                tokio::time::timeout(Duration::from_secs(15), response)
                    .await
                    .expect("an answer in time")
                    .expect("an answer")
                    .status()
                    .as_u16()
            }
        };
        let get = status_of("GET", "http://localhost/v1/responses").await;
        // An answer comes after the server's settings, so they are known now.
        let offered = requests.is_extended_connect_protocol_enabled();
        let connect = status_of("CONNECT", "localhost:80").await;
        let log = write_unit_test_log(
            "responses_websockets_are_offered_over_http1_only",
            &format!(
                "frames over HTTP/1.1: {frames:?}\nover HTTP/2: GET {get}, offered {offered}, CONNECT {connect}\n"
            ),
        );
        assert_eq!(
            frames.last().and_then(|frame| frame["type"].as_str()),
            Some("response.completed"),
            "over HTTP/1.1 it serves a turn after the idle time (log: {})",
            log.display()
        );
        assert!(
            !offered,
            "over HTTP/2 the server offers no WebSocket; once it does, the handler of \
             /v1/responses must hold the request's HeldRequest while its WebSocket is open \
             (log: {})",
            log.display()
        );
        assert!(
            (400..500).contains(&connect),
            "over HTTP/2 no tunnel opens: {connect} (log: {})",
            log.display()
        );
    }

    /// A Cursor `RunSSE` turn that names a session which has ended is
    /// refused `401` before its stream opens and before any round is routed.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cursor_run_sse_for_an_ended_session_is_refused_401() {
        let (upstream, received) = start_recording_responses_upstream().await;
        let proxy = live_proxy_with_session(&upstream).await;
        proxy.read().await.end_session(&WS_SESSION_KEY).await.expect("end the session");
        let state = CursorMockState::new(proxy.clone(), None);
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            format!("Bearer {}", *WS_SESSION_KEY).parse().expect("authorization header"),
        );
        let response = handle_cursor_run_sse(state, headers, Bytes::new()).await;
        let status = response.status().as_u16();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let log = write_unit_test_log(
            "a_cursor_run_sse_for_an_ended_session_is_refused_401",
            &format!(
                "status: {status}\nupstream: {:?}\n",
                received.lock().expect("recorder")
            ),
        );
        assert_eq!(
            status,
            401,
            "the RunSSE turn is refused 401 (log: {})",
            log.display()
        );
        assert!(
            received.lock().expect("recorder").is_empty(),
            "nothing reaches the upstream (log: {})",
            log.display()
        );
    }

    /// A request a prepared session's key admitted fails closed once that
    /// session is gone, even after the proxy no longer remembers the key as
    /// ended: it is never served with the proxy's own provider key.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_admitted_request_fails_closed_once_its_ended_key_is_forgotten() {
        use sha2::Digest as _;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let (upstream, received) = start_recording_responses_upstream().await;
        // Ended keys are remembered for the maximum lifetime: one second.
        let proxy = live_proxy_with_session_lifetime(&upstream, 1).await;
        let client_digest = hex::encode(sha2::Sha256::digest(b"ahcl_unit_client_token_forgotten"));
        let gate = llm_api_proxy::client_auth::ClientGate {
            auth: Arc::new(llm_api_proxy::client_auth::ClientAuth::from_digests([(
                client_digest,
                "ci",
            )])),
            proxy: proxy.clone(),
        };
        let app = Router::new()
            .route(
                "/v1/responses",
                openai_responses_method_router(proxy.clone(), None, false),
            )
            .layer(axum::middleware::from_fn_with_state(
                gate,
                llm_api_proxy::client_auth::require_client_credential,
            ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .expect("serve");
        });
        let body = serde_json::json!({"model": "gpt-5.5", "input": "forgotten"}).to_string();
        let (head, tail) = body.split_at(body.len() / 2);
        let mut tcp = tokio::net::TcpStream::connect(addr).await.expect("connect");
        tcp.write_all(
            format!(
                "POST /v1/responses HTTP/1.1\r\nhost: proxy\r\nauthorization: Bearer {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{head}",
                *WS_SESSION_KEY,
                body.len()
            )
            .as_bytes(),
        )
        .await
        .expect("send the head and half the body");
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        proxy.read().await.end_session(&WS_SESSION_KEY).await.expect("end the session");
        // Past the one-second record, a sweep forgets the ended key.
        tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
        let _ = proxy.read().await.cleanup_expired_sessions().await;
        tcp.write_all(tail.as_bytes()).await.expect("send the rest of the body");
        let mut response = Vec::new();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            tcp.read_to_end(&mut response),
        )
        .await;
        let answer = String::from_utf8_lossy(&response).into_owned();
        let log = write_unit_test_log(
            "a_session_admitted_request_fails_closed_once_its_ended_key_is_forgotten",
            &format!(
                "response: {answer}\nupstream: {:?}\n",
                received.lock().expect("recorder")
            ),
        );
        assert!(
            !spent_proxy_key(&received),
            "the request does not spend the proxy's key (log: {})",
            log.display()
        );
        assert!(
            received.lock().expect("recorder").is_empty(),
            "nothing reaches the upstream (log: {})",
            log.display()
        );
        assert!(
            !answer.contains("client_token_invalid") && answer.contains("ended or expired"),
            "the gate admitted it and its routing refused it (log: {})",
            log.display()
        );
    }

    #[test]
    fn a_session_expiry_beyond_any_date_is_the_latest_date() {
        let now = chrono::Utc::now();
        for seconds in [u64::MAX, 10_000_000_000_000, 9_000_000_000_000_000] {
            assert_eq!(
                session_expires_at(now, std::time::Duration::from_secs(seconds)),
                chrono::DateTime::<chrono::Utc>::MAX_UTC,
                "{seconds}"
            );
        }
        let hundred_years =
            std::time::Duration::from_secs(llm_api_proxy::config::MAX_SESSION_LIMIT_SECONDS);
        assert_eq!(
            (session_expires_at(now, hundred_years) - now).num_seconds() as u64,
            llm_api_proxy::config::MAX_SESSION_LIMIT_SECONDS
        );
    }

    #[test]
    fn native_redirector_marks_raw_mitm_injection_connect_only() {
        let env = native_connect_redirect_env(
            "93.184.216.34:443=127.0.0.1:5555",
            "example.com:443=127.0.0.1:5555",
        );
        let by_key: std::collections::HashMap<_, _> = env.into_iter().collect();

        assert!(!by_key.contains_key("AH_CMDTRACE_ENABLED"));
        assert_eq!(
            by_key["AH_CMDTRACE_CONNECT_REDIRECTS"],
            "93.184.216.34:443=127.0.0.1:5555"
        );
        assert_eq!(
            by_key["AH_CMDTRACE_CONNECT_REDIRECT_HOSTS"],
            "example.com:443=127.0.0.1:5555"
        );
        assert!(
            !native_connect_redirect_env("93.184.216.34:443=127.0.0.1:5555", "")
                .iter()
                .any(|(key, _)| *key == "AH_CMDTRACE_CONNECT_REDIRECT_HOSTS"),
            "no host rules, no variable"
        );
        // Full propagation on every platform (see native_connect_redirect_env).
        assert!(!by_key.contains_key("AH_CMDTRACE_DISABLE_AUTO_PROPAGATION"));
        assert!(!by_key.contains_key("AH_CMDTRACE_HIDE_PRELOAD_ENV"));
    }

    #[test]
    fn route_host_redirect_rules_name_every_routed_host() {
        let routes = parse_mitm_routes(vec![
            "Coding.DashScope.aliyuncs.com.=https://coding.dashscope.aliyuncs.com".to_string(),
            "api.openai.com=https://api.openai.com".to_string(),
            "proxy.example:8443=https://proxy.example:8443".to_string(),
            "[2001:db8::1]=https://example.invalid".to_string(),
            "*.example.com=https://example.invalid".to_string(),
        ])
        .expect("parse routes");
        let mitm: SocketAddr = "127.0.0.1:4000".parse().unwrap();
        let origins: Vec<SocketAddr> = vec!["213.226.0.180:443".parse().unwrap()];

        // Sorted, one per host; the port a key names is kept; keys that are
        // not host names are left out (the native shim would refuse the set).
        assert_eq!(
            route_host_redirect_rules(&origins, &routes, mitm),
            vec![
                "Coding.DashScope.aliyuncs.com:443=127.0.0.1:4000".to_string(),
                "api.openai.com:443=127.0.0.1:4000".to_string(),
                "proxy.example:8443=127.0.0.1:4000".to_string(),
            ]
        );
        // A non-443 origin port adds 443 for each host without its own port.
        let origins: Vec<SocketAddr> = vec!["127.0.0.1:8443".parse().unwrap()];
        let routes = parse_mitm_routes(vec!["api.openai.com=https://api.openai.com".to_string()])
            .expect("parse routes");
        assert_eq!(
            route_host_redirect_rules(&origins, &routes, mitm),
            vec![
                "api.openai.com:443=127.0.0.1:4000".to_string(),
                "api.openai.com:8443=127.0.0.1:4000".to_string(),
            ]
        );
    }

    #[test]
    fn native_redirector_exports_shim_path_for_agent_wrapper_reexec() {
        let shim_path = PathBuf::from("/tmp/libah_command_trace_shim.dylib");
        let redirector = Redirector::Native {
            shim_path: shim_path.clone(),
            redirect_rule: "93.184.216.34:443=127.0.0.1:5555".to_string(),
            redirect_hosts: "example.com:443=127.0.0.1:5555".to_string(),
        };
        let mut child = tokio::process::Command::new("true");

        redirector.inject(&mut child);

        let by_key: std::collections::HashMap<String, String> = child
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|value| {
                    (
                        key.to_string_lossy().into_owned(),
                        value.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();

        assert_eq!(
            by_key.get("AH_CMDTRACE_CONNECT_REDIRECT_SHIM"),
            Some(&shim_path.to_string_lossy().into_owned())
        );
    }

    #[test]
    fn native_hide_preload_skip_count_covers_agent_and_nix_wrappers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let codex = bin_dir.join("codex");
        let wrapped = bin_dir.join(".codex-wrapped");
        std::fs::write(&codex, b"wrapper").expect("codex wrapper");
        std::fs::write(&wrapped, b"real codex").expect("wrapped codex");
        let path_var = std::env::join_paths([bin_dir.as_path()]).expect("PATH");

        assert_eq!(native_hide_preload_skip_count("/tmp/ah"), 2);
        assert_eq!(native_hide_preload_skip_count(&codex.to_string_lossy()), 1);
        assert_eq!(
            resolve_program_on_path_var("codex", &path_var).as_deref(),
            Some(codex.to_string_lossy().as_ref())
        );
        assert_eq!(
            native_hide_preload_skip_count_with_path_var("codex", Some(&path_var)),
            1
        );
        assert_eq!(native_hide_preload_skip_count("/tmp/plain-agent"), 0);
    }

    #[test]
    fn raw_mitm_codex_ca_injection_flag_is_supported_by_cli() {
        use clap::CommandFactory;

        Cli::command()
            .try_get_matches_from([
                "llm-api-proxy",
                "raw-tls-mitm-launch",
                "--origin",
                "93.184.216.34:443",
                "--route",
                "api.openai.com=https://api.openai.com",
                "--out-dir",
                "/tmp/ah-raw-mitm",
                "--inject-codex-ca",
                "--",
                "codex",
                "exec",
                "say hi",
            ])
            .expect("raw-tls-mitm-launch should accept --inject-codex-ca");
    }

    #[test]
    fn raw_mitm_goose_ca_injection_flag_is_supported_by_cli() {
        use clap::CommandFactory;

        Cli::command()
            .try_get_matches_from([
                "llm-api-proxy",
                "raw-tls-mitm-launch",
                "--origin",
                "93.184.216.34:443",
                "--route",
                "api.openai.com=https://api.openai.com",
                "--out-dir",
                "/tmp/ah-raw-mitm",
                "--inject-goose-ca",
                "--",
                "goose",
                "acp",
            ])
            .expect("raw-tls-mitm-launch should accept --inject-goose-ca");
    }

    /// A provider keep-alive handler can retain a capture sender after the
    /// launched agent exits. Shutdown must preserve already-written captures
    /// and return within its bound instead of keeping the REST session alive.
    #[tokio::test]
    async fn raw_mitm_capture_shutdown_is_bounded_with_a_retained_sender() {
        let log_path = write_unit_test_log("raw-mitm-bounded-capture-shutdown", "starting\n");
        let (capture_tx, capture_rx) = broadcast::channel(4);
        let retained_sender = capture_tx.clone();
        let capture_task = tokio::spawn(write_capture_log(capture_rx, log_path.clone()));

        capture_tx
            .send(MitmCapture {
                origin_host: "api.test.local".to_string(),
                upstream_url: "https://api.test.local/v1/messages".to_string(),
                method: "POST".to_string(),
                path: "/v1/messages".to_string(),
                status: 200,
                request_body_bytes: 12,
                response_body_bytes: 34,
                timing: llm_api_proxy::mitm::RequestTiming::default(),
                usage_headers: Default::default(),
                local_answer: false,
            })
            .expect("capture receiver must be live");

        let mut capture_was_flushed = false;
        for _ in 0..100 {
            if std::fs::read_to_string(&log_path)
                .is_ok_and(|contents| contents.contains("api.test.local"))
            {
                capture_was_flushed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            capture_was_flushed,
            "capture must reach the unique test log before shutdown; log={}",
            log_path.display()
        );

        let started = std::time::Instant::now();
        finish_capture_log(capture_tx, capture_task, Duration::from_millis(50))
            .await
            .expect("bounded capture shutdown");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "retained sender must not keep capture shutdown alive; elapsed={:?} log={}",
            started.elapsed(),
            log_path.display()
        );
        assert_eq!(
            retained_sender.receiver_count(),
            0,
            "timed-out capture task must be aborted"
        );
    }

    /// AD-AREQ9 (R7): the per-session capture wrapper runs two runtime
    /// workers, the long-lived servers keep one per CPU, and the override
    /// applies to every subcommand when it is a positive integer.
    #[test]
    fn the_capture_launch_runs_two_workers_unless_overridden() {
        let launch = Cli::try_parse_from([
            "llm-api-proxy",
            "raw-tls-mitm-launch",
            "--origin",
            "93.184.216.34:443",
            "--out-dir",
            "/tmp/ah-raw-mitm",
            "--",
            "true",
        ])
        .expect("parse raw-tls-mitm-launch")
        .command;
        let server = Cli::try_parse_from(["llm-api-proxy", "proxy"]).expect("parse proxy").command;

        assert_eq!(runtime_worker_threads(&launch, None), Some(2));
        assert_eq!(runtime_worker_threads(&server, None), None);
        assert_eq!(runtime_worker_threads(&launch, Some("32")), Some(32));
        assert_eq!(runtime_worker_threads(&server, Some(" 4 ")), Some(4));
        for ignored in ["0", "-1", "many", ""] {
            assert_eq!(
                runtime_worker_threads(&launch, Some(ignored)),
                Some(2),
                "{ignored:?}"
            );
            assert_eq!(
                runtime_worker_threads(&server, Some(ignored)),
                None,
                "{ignored:?}"
            );
        }
    }

    /// RAR1: the account cache-affinity flags parse, build a rewriter and a
    /// ledger, and refuse inconsistent or malformed input before any side
    /// effect of the launch.
    #[test]
    fn raw_mitm_launch_account_cache_flags_build_the_capture() {
        let cli = Cli::try_parse_from([
            "llm-api-proxy",
            "raw-tls-mitm-launch",
            "--origin",
            "93.184.216.34:443",
            "--out-dir",
            "/tmp/ah-raw-mitm",
            "--account-credential",
            "a=/tmp/a.json",
            "--account-credential",
            "b=/tmp/b.json",
            "--active-account",
            "a",
            "--active-account-file",
            "/tmp/active",
            "--cache-affinity-ledger",
            "--",
            "true",
        ])
        .expect("raw-tls-mitm-launch should accept the account cache flags");
        match cli.command {
            Commands::RawTlsMitmLaunch {
                account_credentials,
                active_account,
                active_account_file,
                cache_affinity_ledger,
                ..
            } => {
                assert_eq!(account_credentials, ["a=/tmp/a.json", "b=/tmp/b.json"]);
                assert_eq!(active_account.as_deref(), Some("a"));
                assert_eq!(active_account_file, Some(PathBuf::from("/tmp/active")));
                assert!(cache_affinity_ledger);
            }
            _ => panic!("expected raw-tls-mitm-launch command"),
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let profile = dir.path().join("a.json");
        std::fs::write(
            &profile,
            r#"{"upstream_account_fingerprint":"org-a","headers":{"x-api-key":"k"}}"#,
        )
        .expect("write profile");
        let capture = build_account_cache_capture(
            &AccountCacheCliArgs {
                account_credentials: vec![format!("a={}", profile.display())],
                active_account: Some("a".to_string()),
                active_account_file: None,
                cache_affinity_ledger: true,
                ..AccountCacheCliArgs::default()
            },
            dir.path(),
        )
        .expect("capture");
        let rewriter = capture.rewriter.expect("rewriter");
        assert_eq!(rewriter.active_id().expect("active").as_deref(), Some("a"));
        let ledger = capture.ledger.expect("ledger");
        assert_eq!(
            ledger.path(),
            Some(dir.path().join(CACHE_AFFINITY_LEDGER_FILE).as_path())
        );

        // Negative controls: no flags means no capture; a malformed spec, an
        // active account without profiles, and an unknown active id refuse.
        let none = build_account_cache_capture(&AccountCacheCliArgs::default(), dir.path())
            .expect("empty capture");
        assert!(none.rewriter.is_none() && none.ledger.is_none());
        for args in [
            AccountCacheCliArgs {
                account_credentials: vec!["missing-separator".to_string()],
                ..AccountCacheCliArgs::default()
            },
            AccountCacheCliArgs {
                active_account: Some("a".to_string()),
                ..AccountCacheCliArgs::default()
            },
            AccountCacheCliArgs {
                account_credentials: vec![format!("a={}", profile.display())],
                active_account: Some("nope".to_string()),
                ..AccountCacheCliArgs::default()
            },
        ] {
            assert!(
                build_account_cache_capture(&args, dir.path()).is_err(),
                "{args:?}"
            );
        }
    }

    /// Account Limits Dashboard AL2: the three `--account-limits-*` flags
    /// parse, build the MITM's limit-header recorder together, and are
    /// refused alone or with an unknown agent.
    #[test]
    fn raw_mitm_launch_account_limits_flags_build_the_recorder() {
        let cli = Cli::try_parse_from([
            "llm-api-proxy",
            "raw-tls-mitm-launch",
            "--origin",
            "93.184.216.34:443",
            "--out-dir",
            "/tmp/ah-raw-mitm",
            "--account-limits-database",
            "/tmp/daemon.sqlite",
            "--account-limits-device-id",
            "device-a",
            "--account-limits-agent",
            "claude",
            "--",
            "true",
        ])
        .expect("raw-tls-mitm-launch should accept the account limits flags");
        let Commands::RawTlsMitmLaunch {
            account_limits_database,
            account_limits_device_id,
            account_limits_agent,
            ..
        } = cli.command
        else {
            panic!("expected raw-tls-mitm-launch command");
        };
        let args = AccountCacheCliArgs {
            account_limits_database,
            account_limits_device_id,
            account_limits_agent,
            ..AccountCacheCliArgs::default()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let capture = build_account_cache_capture(&args, dir.path()).expect("capture");
        let recorder = capture.limits.expect("a limit-header recorder");
        let observations = recorder.observations(
            "work-a",
            None,
            [("anthropic-ratelimit-unified-5h-utilization", "0.5")],
            1_000,
        );
        assert_eq!(observations[0].values.account_id, "claude:work-a");
        assert_eq!(observations[0].values.device_id, "device-a");
        assert!(
            build_account_cache_capture(&AccountCacheCliArgs::default(), dir.path())
                .expect("no flags")
                .limits
                .is_none()
        );
        for partial in [
            AccountCacheCliArgs {
                account_limits_device_id: None,
                ..args.clone()
            },
            AccountCacheCliArgs {
                account_limits_database: None,
                ..args.clone()
            },
            AccountCacheCliArgs {
                account_limits_agent: Some("not-an-agent".to_string()),
                ..args.clone()
            },
        ] {
            assert!(
                build_account_cache_capture(&partial, dir.path()).is_err(),
                "{partial:?}"
            );
        }
    }

    /// Account Limits Dashboard AL2c: `--account-limits-ingest` builds the
    /// buffer sink (b) from the two environment variables, never from the
    /// command line; without them, or with an unusable URL, the launch
    /// records nothing rather than failing; it excludes
    /// `--account-limits-database`; and the wrapper's agent never inherits
    /// the variables (the child command's `env_remove`, checked on the
    /// source, since the spawn needs a whole launch).
    #[test]
    fn the_wrapper_keeps_the_ingest_capability_from_its_agent() {
        let cli = Cli::try_parse_from([
            "llm-api-proxy",
            "raw-tls-mitm-launch",
            "--origin",
            "93.184.216.34:443",
            "--out-dir",
            "/tmp/ah-raw-mitm",
            "--account-limits-ingest",
            "--account-limits-device-id=device-a",
            "--account-limits-agent=claude",
            "--",
            "true",
        ])
        .expect("raw-tls-mitm-launch should accept --account-limits-ingest");
        let Commands::RawTlsMitmLaunch {
            account_limits_database,
            account_limits_device_id,
            account_limits_agent,
            account_limits_ingest,
            ..
        } = cli.command
        else {
            panic!("expected raw-tls-mitm-launch command");
        };
        assert!(account_limits_ingest && account_limits_database.is_none());
        let args = AccountCacheCliArgs {
            account_limits_device_id,
            account_limits_agent,
            account_limits_ingest,
            ..AccountCacheCliArgs::default()
        };
        let coordinates = |name: &str| match name {
            ah_rest_api_contract::ACCOUNT_LIMITS_INGEST_URL_ENV => {
                Some("http://127.0.0.1:41733/api/v1".to_string())
            }
            ah_rest_api_contract::ACCOUNT_LIMITS_INGEST_TOKEN_ENV => {
                Some("invented-ingest-token".to_string())
            }
            _ => None,
        };
        let recorder = build_account_limit_recorder_with_env(&args, coordinates)
            .expect("the ingest recorder builds")
            .expect("a recorder");
        let rendered = format!("{recorder:?}");
        assert!(rendered.contains("IngestBufferSink"), "{rendered}");
        assert!(
            rendered.contains("http://127.0.0.1:41733/api/v1/account-limits/observations:batch"),
            "{rendered}"
        );
        assert!(!rendered.contains("invented-ingest-token"), "{rendered}");
        assert!(
            build_account_limit_recorder_with_env(&args, |_| None)
                .expect("no coordinates is no recording, not an error")
                .is_none()
        );
        let unusable = |name: &str| match name {
            ah_rest_api_contract::ACCOUNT_LIMITS_INGEST_URL_ENV => Some("not a url".to_string()),
            _ => Some("invented-ingest-token".to_string()),
        };
        assert!(
            build_account_limit_recorder_with_env(&args, unusable)
                .expect("an unusable URL is no recording")
                .is_none()
        );
        // RA-M1b S3: both options name a launch on the host whose daemon
        // answered. The observations go through the ingest route and the
        // database is only read.
        assert!(
            Cli::try_parse_from([
                "llm-api-proxy",
                "raw-tls-mitm-launch",
                "--origin",
                "93.184.216.34:443",
                "--out-dir",
                "/tmp/ah-raw-mitm",
                "--account-limits-ingest",
                "--account-limits-database=/tmp/daemon.sqlite",
                "--account-limits-device-id=device-a",
                "--account-limits-agent=claude",
                "--",
                "true",
            ])
            .is_ok(),
            "a host launch hands over the ingest route and the database to read"
        );
        let host = AccountCacheCliArgs {
            account_limits_database: Some(std::path::PathBuf::from("/tmp/daemon.sqlite")),
            ..args.clone()
        };
        let routed = build_account_limit_recorder_with_env(&host, coordinates)
            .expect("the host recorder builds")
            .expect("a recorder");
        let rendered = format!("{routed:?}");
        assert!(rendered.contains("DaemonIngestSink"), "{rendered}");
        assert!(!rendered.contains("invented-ingest-token"), "{rendered}");
        // The fallback: no usable coordinates (no daemon answered at launch),
        // so the proxy writes the database itself, as before.
        let direct = build_account_limit_recorder_with_env(&host, |_| None)
            .expect("the host recorder builds")
            .expect("a recorder");
        let rendered = format!("{direct:?}");
        assert!(rendered.contains("DaemonDatabaseSink"), "{rendered}");
        assert!(
            build_account_limit_recorder_with_env(
                &AccountCacheCliArgs {
                    account_limits_device_id: None,
                    ..args.clone()
                },
                coordinates
            )
            .is_err(),
            "the ingest sink still needs the device id"
        );
        let source = include_str!("main.rs");
        for variable in [
            "ACCOUNT_LIMITS_INGEST_URL_ENV",
            "ACCOUNT_LIMITS_INGEST_TOKEN_ENV",
        ] {
            assert!(
                source.contains(&format!(".env_remove(ah_rest_api_contract::{variable})")),
                "the agent's environment loses {variable}"
            );
        }
    }

    /// Account Limits AL22: only a capture wrapper on the host (sink (a))
    /// reports breakage, and only with the outbox coordinates the launcher
    /// hands it. A wrapper inside a sandbox (sink (b)) gets no reporter even
    /// when the coordinates are in its environment, and the agent never
    /// inherits them.
    #[tokio::test]
    async fn test_al22_only_a_host_capture_wrapper_reports_breakage() {
        use llm_api_proxy::breakage_outbox::{BREAKAGE_OUTBOX_TOKEN_ENV, BREAKAGE_OUTBOX_URL_ENV};
        let everything = |name: &str| match name {
            BREAKAGE_OUTBOX_URL_ENV => Some("http://127.0.0.1:41734".to_string()),
            BREAKAGE_OUTBOX_TOKEN_ENV => Some("invented-gui-token-al22".to_string()),
            ah_rest_api_contract::ACCOUNT_LIMITS_INGEST_URL_ENV => {
                Some("http://127.0.0.1:41733/api/v1".to_string())
            }
            ah_rest_api_contract::ACCOUNT_LIMITS_INGEST_TOKEN_ENV => {
                Some("invented-ingest-token".to_string())
            }
            _ => None,
        };
        let sandboxed = AccountCacheCliArgs {
            account_limits_device_id: Some("device-a".to_string()),
            account_limits_agent: Some("claude".to_string()),
            account_limits_ingest: true,
            ..AccountCacheCliArgs::default()
        };
        let recorder = build_account_limit_recorder_with_env(&sandboxed, everything)
            .expect("the ingest recorder builds")
            .expect("a recorder");
        assert!(!recorder.reports_breakage(), "sink (b) never reports");

        let host = AccountCacheCliArgs {
            account_limits_database: Some(PathBuf::from("/tmp/ah-al22-daemon.sqlite")),
            account_limits_ingest: false,
            ..sandboxed.clone()
        };
        let recorder = build_account_limit_recorder_with_env(&host, everything)
            .expect("the host recorder builds")
            .expect("a recorder");
        assert!(
            recorder.reports_breakage(),
            "sink (a) with coordinates reports"
        );
        assert!(!format!("{recorder:?}").contains("invented-gui-token-al22"));
        let without = build_account_limit_recorder_with_env(&host, |_| None)
            .expect("the host recorder builds")
            .expect("a recorder");
        assert!(!without.reports_breakage(), "no coordinates, no reporting");
        let source = include_str!("main.rs");
        for variable in ["BREAKAGE_OUTBOX_URL_ENV", "BREAKAGE_OUTBOX_TOKEN_ENV"] {
            assert!(
                source.contains(&format!(
                    ".env_remove(llm_api_proxy::breakage_outbox::{variable})"
                )),
                "the agent's environment loses {variable}"
            );
        }
    }

    /// `argv` (after the program name) parsed as the binary parses it.
    fn parse_cli(argv: &[&str]) -> Cli {
        let mut full = vec!["llm-api-proxy"];
        full.extend_from_slice(argv);
        Cli::try_parse_from(full).expect("parse")
    }

    /// One argv per command, each a `raw-tls-mitm-launch` shape the
    /// destination depends on, and where each logs with no flag and no
    /// `AH_LOG_FILE`. `None` stands for the standard `llm-api-proxy` file.
    fn log_destination_matrix() -> Vec<(&'static str, Vec<&'static str>, Option<LogDestination>)> {
        const RELAY: &[&str] = &[
            "raw-tls-mitm-launch",
            "--out-dir",
            "/tmp/ah-raw-mitm",
            "--remote-proxy",
            "https://proxy.example.invalid:8443",
            "--remote-proxy-ca",
            "/tmp/ah-raw-mitm/ca.pem",
            "--remote-proxy-ca-sha256",
            "00",
            "--remote-proxy-credential-fifo",
            "/tmp/ah-raw-mitm/credential",
        ];
        const LOCAL: &[&str] = &[
            "raw-tls-mitm-launch",
            "--origin",
            "93.184.216.34:443",
            "--out-dir",
            "/tmp/ah-raw-mitm",
        ];
        let with = |head: &[&'static str], tail: &[&'static str]| {
            head.iter().chain(tail).copied().collect::<Vec<_>>()
        };
        vec![
            (
                "launch sharing the terminal",
                with(LOCAL, &["--inherit-child-stdio", "--", "true"]),
                None,
            ),
            (
                "relay sharing the terminal",
                with(RELAY, &["--inherit-child-stdio", "--", "true"]),
                None,
            ),
            (
                "launch with its own stdio",
                with(LOCAL, &["--", "true"]),
                Some(LogDestination::Stdout),
            ),
            (
                "relay with its own stdio",
                with(RELAY, &["--", "true"]),
                Some(LogDestination::Stderr),
            ),
            ("proxy", vec!["proxy"], Some(LogDestination::Stdout)),
            (
                "raw-tls-mitm",
                vec![
                    "raw-tls-mitm",
                    "--ca-cert",
                    "/ca.pem",
                    "--ca-key",
                    "/ca-key.pem",
                ],
                Some(LogDestination::Stdout),
            ),
            (
                "serve-remote",
                vec![
                    "serve-remote",
                    "--state-dir",
                    "/state",
                    "--public-name",
                    "proxy.example.com",
                    "--device-tokens",
                    "/tokens",
                ],
                Some(LogDestination::Stdout),
            ),
            (
                "serve-remote rotate-ca",
                vec![
                    "serve-remote",
                    "rotate-ca",
                    "--state-dir",
                    "/state",
                    "--public-name",
                    "proxy.example.com",
                ],
                Some(LogDestination::Stdout),
            ),
            (
                "account-cache-simulator",
                vec!["account-cache-simulator", "--config", "/sim.toml"],
                Some(LogDestination::Stdout),
            ),
            (
                "credential-broker-serve",
                vec![
                    "credential-broker-serve",
                    "--dir",
                    "/broker",
                    "--secret-file",
                    "/secret",
                ],
                Some(LogDestination::Stdout),
            ),
            (
                "test-server",
                vec!["test-server", "--scenario-file", "/scenario.yaml"],
                Some(LogDestination::Stdout),
            ),
        ]
    }

    /// Where every command logs, for each of: `--log-file` / `--log-dir`,
    /// `AH_LOG_FILE` only, neither. The flags name a file for every command
    /// and win over `AH_LOG_FILE`; `AH_LOG_FILE` applies only to the launch
    /// `ah` starts, the one sharing the agent's terminal, which never logs to
    /// that terminal; every other command keeps its operator's stdout (the
    /// relay with its own stdio, stderr), so a `proxy` run by hand in an
    /// agent's shell, which inherits `ah`'s `AH_LOG_FILE`, does not log into
    /// `ah`'s file.
    #[test]
    fn every_command_logs_where_its_flags_or_its_starter_say() {
        use super::LogDestination;
        let ah_log_file = || Some(std::ffi::OsString::from("/var/log/ah/session.log"));
        let standard = LogDestination::File(ah_logging::get_standard_log_path_for_component(
            super::LOG_COMPONENT,
        ));
        for (name, argv, unflagged) in log_destination_matrix() {
            let plain = parse_cli(&argv);
            // The commands `ah` starts are exactly the terminal-sharing
            // launches, the ones the matrix gives the standard file.
            let ah_starts = unflagged.is_none();
            let unflagged = unflagged.unwrap_or_else(|| standard.clone());
            assert_eq!(
                LogDestination::resolve(&plain.command, &plain.logging, None),
                unflagged,
                "{name}, neither"
            );
            let with_ah_log_file = if ah_starts {
                LogDestination::File(PathBuf::from("/var/log/ah/session.log"))
            } else {
                unflagged.clone()
            };
            assert_eq!(
                LogDestination::resolve(&plain.command, &plain.logging, ah_log_file()),
                with_ah_log_file,
                "{name}, AH_LOG_FILE only"
            );

            // The flags, before the subcommand and after it (they are
            // global), each with and without `AH_LOG_FILE`.
            let mut before = vec!["--log-file", "/srv/logs/proxy.log"];
            before.extend_from_slice(&argv);
            let mut after = argv.clone();
            let tail = after.iter().position(|arg| *arg == "--").unwrap_or(after.len());
            after.splice(tail..tail, ["--log-file", "/srv/logs/proxy.log"]);
            let mut dir_only = vec!["--log-dir", "/srv/logs"];
            dir_only.extend_from_slice(&argv);
            for (flags, expected) in [
                (before, "/srv/logs/proxy.log"),
                (after, "/srv/logs/proxy.log"),
                (dir_only, "/srv/logs/llm-api-proxy.log"),
            ] {
                let cli = parse_cli(&flags);
                for env in [None, ah_log_file()] {
                    assert_eq!(
                        LogDestination::resolve(&cli.command, &cli.logging, env.clone()),
                        LogDestination::File(PathBuf::from(expected)),
                        "{name}, {flags:?}, AH_LOG_FILE {env:?}"
                    );
                }
            }

            // `--log-level` alone sets a level, not a destination.
            let mut leveled = vec!["--log-level", "trace"];
            leveled.extend_from_slice(&argv);
            let cli = parse_cli(&leveled);
            assert_eq!(
                LogDestination::resolve(&cli.command, &cli.logging, None),
                unflagged,
                "{name}, --log-level only"
            );
        }
    }

    /// An empty `AH_LOG_FILE`, `--log-file` or `--log-dir` names nothing.
    #[test]
    fn an_empty_log_file_names_nothing() {
        use super::LogDestination;
        let standard = LogDestination::File(ah_logging::get_standard_log_path_for_component(
            super::LOG_COMPONENT,
        ));
        let cli = parse_cli(&[
            "--log-file",
            "",
            "--log-dir",
            "",
            "raw-tls-mitm-launch",
            "--origin",
            "93.184.216.34:443",
            "--out-dir",
            "/tmp/ah-raw-mitm",
            "--inherit-child-stdio",
            "--",
            "true",
        ]);
        assert_eq!(
            LogDestination::resolve(&cli.command, &cli.logging, Some("".into())),
            standard
        );
        let proxy = parse_cli(&["--log-file", "", "proxy"]);
        assert_eq!(
            LogDestination::resolve(&proxy.command, &proxy.logging, Some("".into())),
            LogDestination::Stdout
        );
    }

    /// `--log-level` replaces the default filter, on a file and on a
    /// terminal, and wins over the destination's variable
    /// (`AH_LLM_API_PROXY_LOG`, `RUST_LOG`), which an agent's shell inherits
    /// (specs/Logging-Guidelines.md § Environment Variable Integration); the
    /// credential-bearing caps stay.
    #[test]
    fn log_level_sets_the_filter_over_the_variables() {
        use super::{LogDestination, log_filter};
        let has = |filter: &tracing_subscriber::EnvFilter, directive: &str| {
            filter.to_string().split(',').any(|found| found == directive)
        };
        let file = LogDestination::File(PathBuf::from("/var/log/ah/session.log"));
        for destination in [file.clone(), LogDestination::Stdout, LogDestination::Stderr] {
            let (filter, _) = log_filter(
                &destination,
                Some(ah_logging::CliLogLevel::Warn),
                None,
                None,
            );
            assert!(has(&filter, "warn"), "{filter}");
            assert!(
                !filter.to_string().contains("llm_api_proxy=debug"),
                "{filter}"
            );
            assert!(
                filter.to_string().contains("tungstenite::handshake::client=debug"),
                "{filter}"
            );

            // The recorder's quiet `RUST_LOG` and a raised
            // `AH_LLM_API_PROXY_LOG`, both inherited, do not overrule it.
            let (filter, note) = log_filter(
                &destination,
                Some(ah_logging::CliLogLevel::Warn),
                Some("error"),
                Some("trace"),
            );
            assert!(has(&filter, "warn"), "{destination:?}: {filter}");
            assert!(
                !has(&filter, "error") && !has(&filter, "trace"),
                "{destination:?}: {filter}"
            );
            assert_eq!(note, None);
        }
        // A variable that does not parse is not consulted under the flag.
        let (filter, note) = log_filter(
            &file,
            Some(ah_logging::CliLogLevel::Debug),
            None,
            Some("llm_api_proxy=verbose"),
        );
        assert!(has(&filter, "debug"), "{filter}");
        assert_eq!(note, None);
    }

    /// A launch that logs to a file uses the wrapper's own filter, whatever
    /// `RUST_LOG` it inherited (under a recorder, `error`); a log on stdout or
    /// stderr follows `RUST_LOG`.
    #[test]
    fn the_file_log_filter_ignores_an_inherited_rust_log() {
        use super::{LogDestination, log_filter};
        let file = LogDestination::File(PathBuf::from("/var/log/ah/session.log"));
        let to_file = log_filter(&file, None, Some("error"), None).0.to_string();
        assert!(to_file.contains("llm_api_proxy=debug"), "{to_file}");
        assert!(
            !to_file.split(',').any(|directive| directive == "error"),
            "{to_file}"
        );
        for terminal in [LogDestination::Stdout, LogDestination::Stderr] {
            let filter = log_filter(&terminal, None, Some("error"), None).0.to_string();
            assert!(!filter.contains("llm_api_proxy=debug"), "{filter}");
            let unset = log_filter(&terminal, None, None, None).0.to_string();
            assert!(unset.contains("llm_api_proxy=debug"), "{unset}");
        }
    }

    /// `AH_LLM_API_PROXY_LOG` sets the log file's filter in place of the
    /// default, whatever `RUST_LOG` says, and keeps the credential-bearing
    /// caps. An empty value is unset; one that does not parse leaves the
    /// default and a note for the log file that names it. A log on stdout or
    /// stderr follows `RUST_LOG` and ignores it.
    #[test]
    fn the_file_log_filter_follows_ah_llm_api_proxy_log() {
        use super::{LogDestination, log_filter};
        let file = LogDestination::File(PathBuf::from("/var/log/ah/session.log"));

        let (raised, note) = log_filter(&file, None, Some("error"), Some("trace"));
        let raised = raised.to_string();
        assert!(
            raised.split(',').any(|directive| directive == "trace"),
            "{raised}"
        );
        assert!(!raised.contains("llm_api_proxy=debug"), "{raised}");
        assert!(
            raised.contains("tungstenite::handshake::client=debug"),
            "the credential-bearing caps stay: {raised}"
        );
        assert_eq!(note, None);

        let (empty, note) = log_filter(&file, None, None, Some(""));
        assert!(empty.to_string().contains("llm_api_proxy=debug"));
        assert_eq!(note, None, "an empty value is unset");

        let (fallback, note) = log_filter(&file, None, None, Some("llm_api_proxy=verbose"));
        assert!(
            fallback.to_string().contains("llm_api_proxy=debug"),
            "an invalid value leaves the default: {fallback}"
        );
        let note = note.expect("an invalid value is noted");
        assert!(
            note.contains("AH_LLM_API_PROXY_LOG") && note.contains("llm_api_proxy=verbose"),
            "{note}"
        );

        for terminal in [LogDestination::Stdout, LogDestination::Stderr] {
            let (filter, note) = log_filter(&terminal, None, Some("error"), Some("trace"));
            let filter = filter.to_string();
            assert!(
                !filter.split(',').any(|directive| directive == "trace"),
                "{filter}"
            );
            assert_eq!(note, None);
        }
    }

    /// The variable that makes a test binary a child that only sets up the
    /// wrapper's real file logging (`init_tracing`) at the path it holds.
    const INIT_TRACING_CHILD_LOG: &str = "AH_TEST_INVALID_PROXY_LOG_FILE";

    /// In the child of [`run_init_tracing_child`]: set up the file log and
    /// exit. Elsewhere: return. Whether the log file opened is for the
    /// parent to check, from the file.
    fn init_tracing_if_a_child() {
        if let Some(log) = std::env::var_os(INIT_TRACING_CHILD_LOG) {
            drop(super::init_tracing(
                LogDestination::File(PathBuf::from(log)),
                None,
                ah_logging::LogFormat::Plaintext,
            ));
            std::process::exit(0);
        }
    }

    /// The variable that makes a test binary a child that parses the
    /// command line it holds (arguments separated by newlines) as
    /// `llm-api-proxy` does, sets up its logging as `main` does
    /// (`init_logging`), logs [`LOGGING_CHILD_MARKER`] and exits.
    const LOGGING_CHILD_ARGV: &str = "AH_TEST_PROXY_LOGGING_ARGV";

    /// The record the child of [`run_logging_child`] logs.
    const LOGGING_CHILD_MARKER: &str = "logging-child-marker-7f3a";

    /// In the child of [`run_logging_child`]: set up logging from the
    /// command line, log the marker and exit. Elsewhere: return.
    fn init_logging_if_a_child() {
        if let Some(argv) = std::env::var_os(LOGGING_CHILD_ARGV) {
            let argv = argv.to_string_lossy().into_owned();
            let cli = parse_cli(&argv.split('\n').collect::<Vec<_>>());
            let guard = super::init_logging(&cli);
            tracing::info!("{LOGGING_CHILD_MARKER}");
            drop(guard);
            std::process::exit(0);
        }
    }

    /// Re-run `test` of this binary as a child that sets up logging for
    /// `argv`, with `AH_LOG_FILE` set to `ah_log_file` when given. Returns
    /// its stdout and the path of the report written for the run.
    fn run_logging_child(
        test: &str,
        argv: &[&str],
        ah_log_file: Option<&FsPath>,
    ) -> (String, PathBuf) {
        let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
        command
            .args(["--exact", test, "--test-threads=1", "--nocapture"])
            .env(LOGGING_CHILD_ARGV, argv.join("\n"))
            .env_remove(super::PROXY_LOG_ENV)
            .env_remove("RUST_LOG")
            .env_remove(ah_logging::AH_LOG_FILE_ENV);
        if let Some(path) = ah_log_file {
            command.env(ah_logging::AH_LOG_FILE_ENV, path);
        }
        let output = command.reliable_output().expect("the child runs");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let report = write_unit_test_log(
            "logging-child",
            &format!(
                "argv: {argv:?}\nAH_LOG_FILE: {ah_log_file:?}\nstatus: {}\nstdout:\n{stdout}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ),
        );
        assert!(
            output.status.success(),
            "the child succeeds; see {}",
            report.display()
        );
        (stdout, report)
    }

    /// `--log-file` on a command other than the terminal-sharing launch
    /// (`proxy`, as run by hand) writes its log to that file and not to
    /// stdout, even with `AH_LOG_FILE` set; `AH_LOG_FILE` alone does not
    /// take a hand-run `proxy`'s log from its stdout. The test re-runs
    /// itself as a child that sets up logging exactly as `main` does.
    #[test]
    fn log_file_flag_writes_a_hand_run_commands_log_to_that_file() {
        const TEST: &str = "tests::log_file_flag_writes_a_hand_run_commands_log_to_that_file";
        init_logging_if_a_child();
        let dir = tempfile::tempdir().expect("temp dir");
        let named = dir.path().join("proxy.log");
        let ah_log = dir.path().join("ah.log");
        let named_arg = named.to_str().expect("utf-8 temp path");
        let read = |path: &FsPath| std::fs::read_to_string(path).unwrap_or_default();

        let (stdout, report) = run_logging_child(TEST, &["proxy", "--log-file", named_arg], None);
        assert!(
            read(&named).contains(LOGGING_CHILD_MARKER),
            "--log-file after the subcommand writes the file; see {}",
            report.display()
        );
        assert!(
            !stdout.contains(LOGGING_CHILD_MARKER),
            "nothing on stdout; see {}",
            report.display()
        );
        std::fs::remove_file(&named).expect("remove the log");

        let (stdout, report) =
            run_logging_child(TEST, &["--log-file", named_arg, "proxy"], Some(&ah_log));
        assert!(
            read(&named).contains(LOGGING_CHILD_MARKER) && !stdout.contains(LOGGING_CHILD_MARKER),
            "the flag wins over AH_LOG_FILE; see {}",
            report.display()
        );
        assert!(
            !read(&ah_log).contains(LOGGING_CHILD_MARKER),
            "AH_LOG_FILE's file is not written; see {}",
            report.display()
        );

        let (stdout, report) = run_logging_child(TEST, &["proxy"], Some(&ah_log));
        assert!(
            stdout.contains(LOGGING_CHILD_MARKER) && !read(&ah_log).contains(LOGGING_CHILD_MARKER),
            "a hand-run proxy keeps stdout under an inherited AH_LOG_FILE; see {}",
            report.display()
        );
    }

    /// Re-run `test` of this binary as a child with `AH_LLM_API_PROXY_LOG`
    /// set to `value`, logging to a file in a temp dir. Returns its stderr,
    /// the log file's text and the path of the report written for the run.
    fn run_init_tracing_child(test: &str, value: &str) -> (String, String, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        run_init_tracing_child_logging_to(test, value, &dir.path().join("wrapper.log"))
    }

    /// [`run_init_tracing_child`] with the log file at `log`.
    fn run_init_tracing_child_logging_to(
        test: &str,
        value: &str,
        log: &FsPath,
    ) -> (String, String, PathBuf) {
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", test, "--test-threads=1", "--nocapture"])
            .env(INIT_TRACING_CHILD_LOG, log)
            .env(super::PROXY_LOG_ENV, value)
            .env_remove("RUST_LOG")
            .reliable_output()
            .expect("the child runs");
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let log_text = std::fs::read_to_string(log).unwrap_or_default();
        let report = write_unit_test_log(
            "invalid-proxy-log",
            &format!(
                "status: {}\nstderr:\n{stderr}\nlog:\n{log_text}",
                output.status
            ),
        );
        assert!(
            output.status.success(),
            "the child succeeds; see {}",
            report.display()
        );
        (stderr, log_text, report)
    }

    /// An `AH_LLM_API_PROXY_LOG` that does not parse is said in one line on
    /// stderr when the log file is set up, before the agent starts and so
    /// before the wrapper reserves the terminal, in the style of a log file
    /// that cannot be opened; the log file's WARN record says it too. The
    /// test re-runs itself as a child, which sets up the wrapper's real file
    /// logging (`init_tracing`) with the variable set.
    #[test]
    fn an_invalid_ah_llm_api_proxy_log_is_said_on_stderr_before_the_agent_starts() {
        const INVALID: &str = "llm_api_proxy=verbose";
        init_tracing_if_a_child();
        let (stderr, log_text, report) = run_init_tracing_child(
            "tests::an_invalid_ah_llm_api_proxy_log_is_said_on_stderr_before_the_agent_starts",
            INVALID,
        );
        let notices: Vec<&str> =
            stderr.lines().filter(|line| line.contains(super::PROXY_LOG_ENV)).collect();
        assert_eq!(
            notices.len(),
            1,
            "one stderr line names the variable; see {}",
            report.display()
        );
        assert!(
            notices[0].starts_with("llm-api-proxy: ")
                && notices[0].contains(INVALID)
                && notices[0].contains(super::DEFAULT_LOG_FILTER),
            "the line names the wrapper, the value and the filter kept: {}",
            notices[0]
        );
        assert!(
            log_text
                .lines()
                .any(|line| line.contains("WARN") && line.contains(super::PROXY_LOG_ENV)),
            "the log file has the WARN record too; see {}",
            report.display()
        );
    }

    /// The stderr line for an `AH_LLM_API_PROXY_LOG` that does not parse is
    /// scrubbed exactly as the log file's WARN record is
    /// (`redact_secret_tokens`, the scrub of `ah_logging`'s writer): a
    /// credential pasted into the variable reaches neither, and the line says
    /// what the record says. That holds for a key after a newline too, which
    /// the quoted value shows as `\n`, a word character before the key.
    #[test]
    fn the_stderr_line_for_an_invalid_ah_llm_api_proxy_log_is_scrubbed_like_the_log_record() {
        const DEVICE_TOKEN: &str = "ahpx_canaryDEVICE0123456789";
        const OPENAI_KEY: &str = "sk-canaryOPENAI0123456789abcdef";
        init_tracing_if_a_child();
        for (value, leaks) in [
            (
                format!("llm_api_proxy={DEVICE_TOKEN}"),
                ["ahpx_", "canaryDEVICE"],
            ),
            (
                format!("llm_api_proxy=x\n{OPENAI_KEY}"),
                ["sk-canary", "canaryOPENAI"],
            ),
        ] {
            assert_scrubbed_like_the_log_record(&value, leaks);
        }
    }

    /// Run the child with `AH_LLM_API_PROXY_LOG` set to `value`: none of
    /// `leaks` reaches its stderr or its log, and its one stderr line ends
    /// the log's WARN record.
    fn assert_scrubbed_like_the_log_record(value: &str, leaks: [&str; 2]) {
        let (stderr, log_text, report) = run_init_tracing_child(
            "tests::the_stderr_line_for_an_invalid_ah_llm_api_proxy_log_is_scrubbed_like_the_log_record",
            value,
        );
        for leaked in leaks {
            assert!(
                !stderr.contains(leaked) && !log_text.contains(leaked),
                "{leaked} reached stderr or the log; see {}",
                report.display()
            );
        }
        let notices: Vec<&str> =
            stderr.lines().filter(|line| line.contains(super::PROXY_LOG_ENV)).collect();
        assert_eq!(
            notices.len(),
            1,
            "one stderr line names the variable; see {}",
            report.display()
        );
        let said = notices[0].strip_prefix("llm-api-proxy: ").expect("the wrapper's line");
        assert!(
            log_text.lines().any(|line| line.contains("WARN") && line.ends_with(said)),
            "the WARN record says what the stderr line says; see {}",
            report.display()
        );
    }

    /// A log file that cannot be opened does not hide an
    /// `AH_LLM_API_PROXY_LOG` that does not parse: both are said, one line
    /// each and the log file's first, before the agent starts. The operator
    /// who set the variable learns that it was not used, as with a log file.
    #[test]
    fn an_invalid_ah_llm_api_proxy_log_is_said_when_the_log_file_cannot_be_opened() {
        const INVALID: &str = "llm_api_proxy=verbose";
        init_tracing_if_a_child();
        let dir = tempfile::tempdir().expect("temp dir");
        // A regular file where the log's directory should be: the log file
        // cannot be created beneath it.
        let not_a_dir = dir.path().join("not-a-dir");
        std::fs::write(&not_a_dir, b"").expect("a plain file");
        let (stderr, _, report) = run_init_tracing_child_logging_to(
            "tests::an_invalid_ah_llm_api_proxy_log_is_said_when_the_log_file_cannot_be_opened",
            INVALID,
            &not_a_dir.join("wrapper.log"),
        );
        let lines: Vec<&str> = stderr.lines().filter(|line| !line.trim().is_empty()).collect();
        assert_eq!(
            lines.len(),
            2,
            "one line for the log file, one for the filter; see {}",
            report.display()
        );
        assert!(
            lines[0].starts_with("llm-api-proxy: ")
                && lines[0].contains("cannot open the log file"),
            "the log file's line is said first; see {}",
            report.display()
        );
        assert!(
            lines[1].starts_with("llm-api-proxy: ")
                && lines[1].contains(super::PROXY_LOG_ENV)
                && lines[1].contains(INVALID),
            "the filter's line is said after it; see {}",
            report.display()
        );
    }

    /// The panic trigger is a test hook of a build with debug assertions,
    /// which tests are: it follows `AH_LLM_API_PROXY_TEST_PANIC_TRIGGER`. A
    /// build without them does not compile it in.
    #[test]
    #[cfg(debug_assertions)]
    fn the_panic_trigger_follows_its_variable() {
        use super::test_panic_trigger;
        let trigger = test_panic_trigger(|name| {
            assert_eq!(name, "AH_LLM_API_PROXY_TEST_PANIC_TRIGGER");
            Some("/tmp/trigger".into())
        });
        assert_eq!(trigger, Some(PathBuf::from("/tmp/trigger")));
        assert_eq!(test_panic_trigger(|_| None), None);
    }

    #[test]
    fn credential_bearing_log_targets_parse() {
        for directive in super::CREDENTIAL_BEARING_LOG_TARGETS {
            assert!(
                directive.parse::<tracing_subscriber::filter::Directive>().is_ok(),
                "{directive}"
            );
        }
    }

    /// `serve-remote` requires its listener options, and `serve-remote
    /// rotate-ca` needs only the state directory and public names (and
    /// refuses listener options).
    #[test]
    fn serve_remote_cli_parses_the_token_verifier_choice() {
        let base = [
            "llm-api-proxy",
            "serve-remote",
            "--state-dir",
            "/tmp/state",
            "--public-name",
            "localhost",
        ];
        let parse = |extra: &[&str]| {
            let mut argv: Vec<&str> = base.to_vec();
            argv.extend_from_slice(extra);
            Cli::try_parse_from(argv)
        };
        let cli = parse(&[
            "--token-verifier",
            "server:http://127.0.0.1:3001",
            "--server-service-token-file",
            "/tmp/service-token",
            "--token-cache-ttl",
            "0",
        ])
        .expect("server verifier parses");
        match cli.command {
            Commands::ServeRemote { action: None, args } => {
                assert_eq!(
                    args.token_verifier,
                    Some(TokenVerifierSpec::Server(
                        "http://127.0.0.1:3001".to_string()
                    ))
                );
                assert_eq!(args.token_cache_ttl, 0);
                assert_eq!(args.token_revalidate_interval, 30);
            }
            _ => panic!("expected serve-remote"),
        }
        assert!(
            parse(&["--token-verifier", "file:/tmp/tokens"]).is_ok(),
            "a file verifier parses"
        );
        assert!(parse(&[]).is_err(), "a verifier is required");
        assert!(
            parse(&[
                "--device-tokens",
                "/tmp/t",
                "--token-verifier",
                "file:/tmp/t"
            ])
            .is_err(),
            "--device-tokens and --token-verifier conflict"
        );
        assert!(parse(&["--token-verifier", "ldap:x"]).is_err());
        assert!(parse(&["--token-verifier", "server:"]).is_err());
        // There is no flag that takes the service token itself.
        assert!(
            parse(&[
                "--token-verifier",
                "server:http://x",
                "--service-token",
                "ahps_x"
            ])
            .is_err()
        );
    }

    /// The admin surface's flags parse on both commands, `--admin-token-file`
    /// is the token-file mode, and naming two modes is refused.
    #[test]
    fn admin_flags_parse_on_proxy_and_serve_remote() {
        use llm_api_proxy::admin::AdminAuthConfig;
        let serve_remote = |extra: &[&str]| {
            let mut args = vec![
                "llm-api-proxy",
                "serve-remote",
                "--state-dir",
                "/tmp/state",
                "--public-name",
                "localhost",
                "--device-tokens",
                "/tmp/tokens",
            ];
            args.extend_from_slice(extra);
            Cli::try_parse_from(args)
        };
        let admin_of = |cli: Cli| match cli.command {
            Commands::ServeRemote { action: None, args } => args.admin,
            Commands::Proxy { admin, .. } => admin,
            _ => panic!("unexpected command"),
        };

        let admin = admin_of(serve_remote(&[]).expect("no admin flags"));
        assert_eq!(admin.auth_config(), None);
        assert_eq!(admin.admin_listen, None);

        let admin = admin_of(
            serve_remote(&[
                "--admin-auth",
                "token-hashes:/etc/ah/admin",
                "--admin-listen",
                "127.0.0.1:9464",
            ])
            .expect("admin flags"),
        );
        assert_eq!(
            admin.auth_config(),
            Some(AdminAuthConfig::TokenHashes {
                path: PathBuf::from("/etc/ah/admin")
            })
        );
        assert_eq!(
            admin.admin_listen,
            Some("127.0.0.1:9464".parse().expect("addr"))
        );

        let admin = admin_of(
            serve_remote(&["--admin-token-file", "/etc/ah/admin-token"]).expect("token file"),
        );
        assert_eq!(
            admin.auth_config(),
            Some(AdminAuthConfig::TokenFile {
                path: PathBuf::from("/etc/ah/admin-token")
            })
        );
        assert!(
            serve_remote(&["--admin-auth", "none", "--admin-token-file", "/x"]).is_err(),
            "two admin modes are refused"
        );
        assert!(
            serve_remote(&["--admin-auth", "open"]).is_err(),
            "an unknown mode is refused"
        );

        let admin = admin_of(
            Cli::try_parse_from(["llm-api-proxy", "proxy", "--admin-auth", "none"])
                .expect("proxy admin flags"),
        );
        assert_eq!(admin.auth_config(), Some(AdminAuthConfig::None));
    }

    #[test]
    fn serve_remote_limit_observation_flush_interval_is_15_s_and_at_least_1() {
        let base = [
            "llm-api-proxy",
            "serve-remote",
            "--state-dir",
            "/tmp/state",
            "--public-name",
            "localhost",
            "--device-tokens",
            "/tmp/tokens",
        ];
        let flush_secs = |extra: &[&str]| -> Result<u64, clap::Error> {
            let cli = Cli::try_parse_from(base.iter().chain(extra.iter()).copied())?;
            match cli.command {
                Commands::ServeRemote { action: None, args } => {
                    Ok(args.limit_observation_flush_secs)
                }
                _ => panic!("expected serve-remote"),
            }
        };
        assert_eq!(
            flush_secs(&[]).expect("parses"),
            15,
            "AL17 sink (c): 15 s by default"
        );
        assert_eq!(
            flush_secs(&["--limit-observation-flush-secs", "1"]).expect("parses"),
            1
        );
        assert!(
            flush_secs(&["--limit-observation-flush-secs", "0"]).is_err(),
            "a value below 1 is refused at start"
        );
    }

    #[test]
    fn serve_remote_cli_parses_listener_and_rotate_ca() {
        let cli = Cli::try_parse_from([
            "llm-api-proxy",
            "serve-remote",
            "--state-dir",
            "/tmp/state",
            "--public-name",
            "localhost",
            "--public-name",
            "192.0.2.10",
            "--device-tokens",
            "/tmp/tokens",
            "--route",
            "api.anthropic.com=https://localhost:1",
        ])
        .expect("serve-remote parses");
        match cli.command {
            Commands::ServeRemote { action: None, args } => {
                assert_eq!(
                    args.listen,
                    "127.0.0.1:18443".parse::<SocketAddr>().expect("addr")
                );
                assert_eq!(args.public_names.len(), 2);
                assert_eq!(args.routes.len(), 1);
            }
            _ => panic!("expected serve-remote"),
        }

        assert!(
            Cli::try_parse_from(["llm-api-proxy", "serve-remote", "--state-dir", "/tmp/state"])
                .is_err(),
            "serve-remote without public names and tokens is refused"
        );
        assert!(
            Cli::try_parse_from([
                "llm-api-proxy",
                "serve-remote",
                "--state-dir",
                "/tmp/state",
                "--public-name",
                "localhost",
                "--device-tokens",
                "/tmp/tokens",
                "--route",
                "www.example.com",
            ])
            .is_err(),
            "a --route without HOST=URL is refused"
        );

        let cli = Cli::try_parse_from([
            "llm-api-proxy",
            "serve-remote",
            "rotate-ca",
            "--state-dir",
            "/tmp/state",
            "--public-name",
            "localhost",
        ])
        .expect("rotate-ca parses");
        assert!(matches!(
            cli.command,
            Commands::ServeRemote {
                action: Some(ServeRemoteAction::RotateCa { .. }),
                ..
            }
        ));
        assert!(
            Cli::try_parse_from([
                "llm-api-proxy",
                "serve-remote",
                "--state-dir",
                "/tmp/state",
                "rotate-ca",
                "--state-dir",
                "/tmp/state",
                "--public-name",
                "localhost",
            ])
            .is_err(),
            "listener options do not combine with rotate-ca"
        );
    }

    #[test]
    fn raw_mitm_disable_http2_flags_are_supported_by_cli() {
        let cli = Cli::try_parse_from([
            "llm-api-proxy",
            "raw-tls-mitm",
            "--ca-cert",
            "/tmp/ca.pem",
            "--ca-key",
            "/tmp/ca-key.pem",
            "--route",
            "api.openai.com=https://api.openai.com",
            "--disable-http2",
        ])
        .expect("raw-tls-mitm should accept --disable-http2");
        match cli.command {
            Commands::RawTlsMitm { disable_http2, .. } => assert!(disable_http2),
            _ => panic!("expected raw-tls-mitm command"),
        }

        let cli = Cli::try_parse_from([
            "llm-api-proxy",
            "raw-tls-mitm-launch",
            "--origin",
            "93.184.216.34:443",
            "--route",
            "api.openai.com=https://api.openai.com",
            "--out-dir",
            "/tmp/ah-raw-mitm",
            "--disable-http2",
            "--",
            "codex",
            "exec",
            "say hi",
        ])
        .expect("raw-tls-mitm-launch should accept --disable-http2");
        match cli.command {
            Commands::RawTlsMitmLaunch { disable_http2, .. } => assert!(disable_http2),
            _ => panic!("expected raw-tls-mitm-launch command"),
        }
    }

    /// `--trust-dir` parses beside an out-dir given as a descriptor, and is
    /// absent without the flag (`llm_api_proxy::trust_dir`).
    #[test]
    fn raw_mitm_launch_parses_a_trust_dir_beside_a_descriptor_out_dir() {
        let parse = |extra: &[&str]| {
            let mut args = vec![
                "llm-api-proxy",
                "raw-tls-mitm-launch",
                "--origin",
                "93.184.216.34:443",
                "--out-dir",
                "/proc/self/fd/9",
            ];
            args.extend_from_slice(extra);
            args.extend_from_slice(&["--", "codex"]);
            let cli = Cli::try_parse_from(args).expect("raw-tls-mitm-launch should parse");
            let Commands::RawTlsMitmLaunch {
                out_dir, trust_dir, ..
            } = cli.command
            else {
                panic!("expected raw-tls-mitm-launch command");
            };
            (out_dir, trust_dir)
        };
        let (out_dir, trust_dir) = parse(&["--trust-dir", "/tmp/ah-launch/trust"]);
        assert_eq!(out_dir, PathBuf::from("/proc/self/fd/9"));
        assert_eq!(trust_dir, Some(PathBuf::from("/tmp/ah-launch/trust")));
        assert_eq!(parse(&[]).1, None);
    }

    /// The relay launch hands its child the out-dir by name: `--trust-dir`
    /// is refused beside `--remote-proxy`.
    #[test]
    fn raw_mitm_launch_refuses_a_trust_dir_with_remote_proxy() {
        let error = Cli::try_parse_from([
            "llm-api-proxy",
            "raw-tls-mitm-launch",
            "--out-dir",
            "/tmp/ah-raw-mitm",
            "--trust-dir",
            "/tmp/ah-raw-mitm-trust",
            "--remote-proxy",
            "https://proxy.example.invalid:8443",
            "--remote-proxy-ca",
            "/tmp/ah-raw-mitm/ca.pem",
            "--remote-proxy-ca-sha256",
            "00",
            "--remote-proxy-credential-fifo",
            "/tmp/ah-raw-mitm/credential",
            "--",
            "codex",
        ])
        .err()
        .expect("--trust-dir with --remote-proxy should be refused");
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    /// SAC-M16 (Proxy-Delivery.md § "Start and lifecycle"):
    /// `--agent-config-delivery` carries the launcher's spec; a spec without
    /// a ledger records into the capture directory, and a spec that does not
    /// parse, does not validate or asks for nothing edits nothing instead of
    /// failing the launch.
    #[test]
    fn raw_mitm_launch_builds_the_agent_config_delivery_from_its_flag() {
        let out_dir = tempfile::tempdir().expect("tempdir");
        let spec = serde_json::json!({
            "session_id": "ses-flag",
            "experiment_flag": {"values": ["agent-config.instructions.agents-md"]}
        })
        .to_string();
        let cli = Cli::try_parse_from([
            "llm-api-proxy",
            "raw-tls-mitm-launch",
            "--origin",
            "93.184.216.34:443",
            "--out-dir",
            "/tmp/ah-raw-mitm",
            "--agent-config-delivery",
            &spec,
            "--",
            "agy",
        ])
        .expect("raw-tls-mitm-launch should accept --agent-config-delivery");
        let Commands::RawTlsMitmLaunch {
            agent_config_delivery,
            ..
        } = cli.command
        else {
            panic!("expected raw-tls-mitm-launch command");
        };
        assert_eq!(agent_config_delivery.as_deref(), Some(spec.as_str()));

        let stage = build_agent_config_delivery(&spec, out_dir.path()).expect("a valid spec");
        assert_eq!(
            stage.ledger_path(),
            out_dir
                .path()
                .join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE)
        );
        assert!(stage.edits(
            "daily-cloudcode-pa.googleapis.com",
            "POST",
            "/v1internal:listExperiments"
        ));
        assert!(build_agent_config_delivery("{not json", out_dir.path()).is_none());
        assert!(
            build_agent_config_delivery(r#"{"session_id":"s"}"#, out_dir.path()).is_none(),
            "a spec that asks for nothing builds no stage"
        );
        assert!(
            build_agent_config_delivery(
                r#"{"session_id":"s","experiment_flag":{"values":[]}}"#,
                out_dir.path()
            )
            .is_none(),
            "a spec that does not validate builds no stage"
        );
    }

    /// Agent Notification Channel M9: `--monitor-bootstrap` carries the
    /// launcher's spec; a spec without a ledger records into the capture
    /// directory, and a spec that does not parse or validate leaves the
    /// session unbootstrapped instead of failing the launch.
    #[test]
    fn raw_mitm_launch_builds_the_monitor_bootstrap_from_its_flag() {
        let out_dir = tempfile::tempdir().expect("tempdir");
        let spec = serde_json::json!({
            "agent": "claude_code", "agent_version": "2.1.272",
            "verified_first": "2.1.140", "verified_last": "2.1.300",
            "user_agent_product": "claude-cli",
            "tool": {"name": "Monitor", "command_field": "command",
                     "description_field": "description", "persistent_field": "persistent",
                     "deadline_field": "timeout_ms", "deadline_max_ms": 3600000},
            "session_id": "ses-flag", "org_id": "org-flag", "database": null,
            "command": "AH_SESSION_ID=ses-flag ah agent notifications --session=ses-flag",
            "ledger": null
        })
        .to_string();
        let cli = Cli::try_parse_from([
            "llm-api-proxy",
            "raw-tls-mitm-launch",
            "--origin",
            "93.184.216.34:443",
            "--out-dir",
            "/tmp/ah-raw-mitm",
            "--monitor-bootstrap",
            &spec,
            "--",
            "claude",
        ])
        .expect("raw-tls-mitm-launch should accept --monitor-bootstrap");
        let Commands::RawTlsMitmLaunch {
            monitor_bootstrap, ..
        } = cli.command
        else {
            panic!("expected raw-tls-mitm-launch command");
        };
        assert_eq!(monitor_bootstrap.as_deref(), Some(spec.as_str()));

        let bootstrap = build_monitor_bootstrap(&spec, out_dir.path()).expect("a valid spec");
        assert_eq!(
            bootstrap.ledger().path(),
            out_dir
                .path()
                .join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE)
        );
        assert_eq!(bootstrap.spec().session_id, "ses-flag");
        assert_eq!(
            bootstrap.spec().org_id,
            "org-flag",
            "the presence lookup's organization comes from the spec, not the proxy's environment"
        );
        assert!(build_monitor_bootstrap("{not json", out_dir.path()).is_none());
        let mut no_org: serde_json::Value = serde_json::from_str(&spec).expect("spec JSON");
        no_org.as_object_mut().expect("object").remove("org_id");
        let no_org = no_org.to_string();
        assert!(
            build_monitor_bootstrap(&no_org, out_dir.path()).is_none(),
            "a spec that names no organization is refused"
        );
        let blank_command = spec.replace(
            "AH_SESSION_ID=ses-flag ah agent notifications --session=ses-flag",
            "",
        );
        assert!(build_monitor_bootstrap(&blank_command, out_dir.path()).is_none());
    }

    /// `FM-AREQ37`: `--prefix-normalization` carries the Manager host's
    /// spec, the stage records into the capture directory's ledger, and a spec
    /// that does not parse or validate fails the launch. It cannot be combined
    /// with `--remote-proxy`, whose relay rewrites nothing.
    #[test]
    fn raw_mitm_launch_builds_the_prefix_normalization_from_its_flag() {
        let out_dir = tempfile::tempdir().expect("tempdir");
        let spec = r#"{"rules":["agy_conversation_id","agy_fork_notice"]}"#;
        let cli = Cli::try_parse_from([
            "llm-api-proxy",
            "raw-tls-mitm-launch",
            "--origin",
            "93.184.216.34:443",
            "--out-dir",
            "/tmp/ah-raw-mitm",
            "--prefix-normalization",
            spec,
            "--",
            "agy",
        ])
        .expect("raw-tls-mitm-launch should accept --prefix-normalization");
        let Commands::RawTlsMitmLaunch {
            prefix_normalization,
            ..
        } = cli.command
        else {
            panic!("expected raw-tls-mitm-launch command");
        };
        assert_eq!(prefix_normalization.as_deref(), Some(spec));
        let stage = build_prefix_normalization(spec, out_dir.path()).expect("a valid spec");
        assert_eq!(
            stage.spec(),
            &ah_domain_types::prefix_normalization::PrefixNormalizationSpec::agy_in_process_fork()
        );
        assert!(
            out_dir
                .path()
                .join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE)
                .exists()
        );
        assert!(build_prefix_normalization("{not json", out_dir.path()).is_err());
        assert!(build_prefix_normalization(r#"{"rules":[]}"#, out_dir.path()).is_err());
        assert!(
            build_prefix_normalization(r#"{"rules":["codex_item_id"]}"#, out_dir.path()).is_err()
        );
        let relay = |with_stage: bool| {
            let mut args = vec![
                "llm-api-proxy",
                "raw-tls-mitm-launch",
                "--out-dir",
                "/tmp/ah-raw-mitm",
                "--remote-proxy",
                "https://proxy.example:8443",
                "--remote-proxy-ca",
                "/tmp/ca.pem",
                "--remote-proxy-ca-sha256",
                "00",
                "--remote-proxy-credential-fifo",
                "/tmp/fifo",
            ];
            if with_stage {
                args.extend(["--prefix-normalization", spec]);
            }
            args.extend(["--", "agy"]);
            Cli::try_parse_from(args)
        };
        assert!(relay(false).is_ok(), "the relay's own arguments parse");
        assert!(relay(true).is_err(), "the relay applies no local stage");
    }

    /// `FM-AREQ36`: `--manager-feed` carries the Manager host's spec, the
    /// stage records into the capture directory's ledger, and a spec that does
    /// not parse or validate fails the launch (never a baseline without its
    /// stage). It cannot be combined with `--remote-proxy`: in fleet mode the
    /// spec travels in the capture-session request instead.
    #[test]
    fn raw_mitm_launch_builds_the_manager_feed_from_its_flag() {
        let out_dir = tempfile::tempdir().expect("tempdir");
        let state_dir = out_dir.path().join("feed");
        let spec = serde_json::json!({
            "role": "baseline",
            "baseline_conversation": "3C7A9F12-5B6E-4D8A-9C01-2E3F4A5B6C7D",
            "state_dir": state_dir,
        })
        .to_string();
        let cli = Cli::try_parse_from([
            "llm-api-proxy",
            "raw-tls-mitm-launch",
            "--origin",
            "93.184.216.34:443",
            "--out-dir",
            "/tmp/ah-raw-mitm",
            "--manager-feed",
            &spec,
            "--",
            "claude",
        ])
        .expect("raw-tls-mitm-launch should accept --manager-feed");
        let Commands::RawTlsMitmLaunch { manager_feed, .. } = cli.command else {
            panic!("expected raw-tls-mitm-launch command");
        };
        assert_eq!(manager_feed.as_deref(), Some(spec.as_str()));
        let stage = build_manager_feed(&spec, out_dir.path()).expect("a valid spec");
        assert_eq!(
            stage.spec().baseline_conversation,
            "3c7a9f12-5b6e-4d8a-9c01-2e3f4a5b6c7d"
        );
        assert!(
            out_dir
                .path()
                .join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE)
                .exists()
        );
        assert!(build_manager_feed("{not json", out_dir.path()).is_err());
        let relative = spec.replace(&*state_dir.to_string_lossy(), "feed");
        assert!(build_manager_feed(&relative, out_dir.path()).is_err());
        let not_a_conversation = spec.replace("3C7A9F12-5B6E-4D8A-9C01-2E3F4A5B6C7D", "baseline");
        assert!(build_manager_feed(&not_a_conversation, out_dir.path()).is_err());
        let relay = |feed: Option<&str>| {
            let mut args = vec![
                "llm-api-proxy",
                "raw-tls-mitm-launch",
                "--out-dir",
                "/tmp/ah-raw-mitm",
                "--remote-proxy",
                "https://proxy.example:8443",
                "--remote-proxy-ca",
                "/tmp/ca.pem",
                "--remote-proxy-ca-sha256",
                "00",
                "--remote-proxy-credential-fifo",
                "/tmp/fifo",
            ];
            if let Some(feed) = feed {
                args.extend(["--manager-feed", feed]);
            }
            args.extend(["--", "claude"]);
            Cli::try_parse_from(args)
        };
        assert!(
            relay(None).is_ok(),
            "the relay command line parses without the flag"
        );
        assert!(
            relay(Some(&spec)).is_err(),
            "--manager-feed conflicts with --remote-proxy"
        );
    }

    /// HD-AREQ6: the request-rewriting proxy's Responses WebSocket keeps,
    /// for the held overload sequence, the handshake headers that say whose
    /// turns the socket carries: Codex's `x-openai-subagent` and its
    /// `x-codex-turn-metadata` (whose `thread_source` is the only mark of
    /// its TUI's title thread), and no credential. A title thread's socket
    /// then does not take part in the main conversation's sequence.
    #[test]
    fn responses_websocket_keeps_the_role_headers_of_its_handshake() {
        use axum::http::{HeaderName, HeaderValue};
        let mut headers = HeaderMap::new();
        headers.insert(
            "user-agent",
            HeaderValue::from_static("codex-tui/0.167.1 (NixOS 26.5.0; x86_64)"),
        );
        headers.insert(
            HeaderName::from_static("x-codex-turn-metadata"),
            HeaderValue::from_static(r#"{"request_kind":"turn","thread_source":"thread_title"}"#),
        );
        headers.insert(
            "authorization",
            HeaderValue::from_static("Bearer sk-not-kept"),
        );
        let kept = responses_websocket_role_headers(&headers);
        assert!(
            kept.iter().all(|(name, _)| name != "authorization"),
            "no credential: {kept:?}"
        );
        assert!(
            !llm_api_proxy::overload_sequence::takes_part(&kept),
            "the title thread's socket is not the main conversation's: {kept:?}"
        );
        headers.remove("x-codex-turn-metadata");
        headers.insert(
            HeaderName::from_static("x-openai-subagent"),
            HeaderValue::from_static("review"),
        );
        assert!(
            !llm_api_proxy::overload_sequence::takes_part(&responses_websocket_role_headers(
                &headers
            )),
            "a review sub-agent's socket"
        );
        headers.remove("x-openai-subagent");
        assert!(
            llm_api_proxy::overload_sequence::takes_part(&responses_websocket_role_headers(
                &headers
            )),
            "an unmarked socket is the main conversation's"
        );
    }

    /// Agent Notification Channel M9: the managed proxy reduces a request's
    /// headers to the few it acts on before routing it, and the monitor
    /// bootstrap tells the session's own top-level conversation from a
    /// sub-agent's or a nested process's by the harness's
    /// conversation-identity headers. Dropping them here would leave every
    /// managed-proxy session unbootstrapped (its pinned conversation id never
    /// seen) and a sub-agent indistinguishable from the main loop.
    #[test]
    fn extract_headers_for_proxy_keeps_the_conversation_identity_headers() {
        use axum::http::{HeaderName, HeaderValue};
        let mut headers = HeaderMap::new();
        headers.insert(
            "user-agent",
            HeaderValue::from_static("claude-cli/2.1.272 (external, cli)"),
        );
        headers.insert(
            HeaderName::from_static("x-claude-code-session-id"),
            HeaderValue::from_static("5d0c7a1b-9e2f-4a3b-8c4d-6e7f8a9b0c1d"),
        );
        headers.insert(
            HeaderName::from_static("x-claude-code-agent-id"),
            HeaderValue::from_static("a50d7ee7e88a6a0db"),
        );
        headers.insert("x-unrelated", HeaderValue::from_static("agent-header"));
        headers.insert("connection", HeaderValue::from_static("keep-alive"));
        headers.insert("content-length", HeaderValue::from_static("42"));
        let relayed = extract_headers_for_proxy(&headers);
        let translated = extract_session_headers_for_proxy(&headers);
        for kept in [&relayed, &translated] {
            for name in ah_domain_types::monitor_bootstrap::CONVERSATION_IDENTITY_HEADERS {
                assert_eq!(
                    kept.get(*name).map(String::as_str),
                    headers.get(*name).and_then(|value| value.to_str().ok()),
                    "{name} reaches the monitor bootstrap: {kept:?}"
                );
            }
            assert_eq!(
                kept.get("x-claude-code-session-id").map(String::as_str),
                Some("5d0c7a1b-9e2f-4a3b-8c4d-6e7f8a9b0c1d")
            );
            assert!(!kept.contains_key("connection"), "{kept:?}");
            assert!(!kept.contains_key("content-length"), "{kept:?}");
        }
        // A relaying route keeps the agent's other headers to forward them
        // (ACS-M2, decision Q6); a translating route reads only its few.
        assert_eq!(
            relayed.get("x-unrelated").map(String::as_str),
            Some("agent-header")
        );
        assert!(!translated.contains_key("x-unrelated"), "{translated:?}");
    }

    /// The real config path activates the shielding transform only when
    /// `mode != off` and known values resolve: `off`/unset → both hooks stay
    /// inactive; `on`/`strict` with a declared secret → request runtime +
    /// response rehydrator are built from one shared map (so the placeholder a
    /// value tokenizes to reverses to the same value).
    ///
    /// **TPWI M16 deliverable 2**, in this repo's one production wiring of it:
    /// the same loop runs for both session trust classes with exactly one
    /// variable changed, and asserts
    ///
    /// - `trusted-local` → a rehydrator exists and round-trips the placeholder;
    /// - `third-party-no-store` → `response_rehydrator` is `None` *while the
    ///   request side still shields*, so the absence is the un-shield being
    ///   unrepresentable rather than shielding being switched off.
    ///
    /// The `None` half on its own would be satisfied by a build that never
    /// constructs a rehydrator at all, which is why the trusted-local half is in
    /// the same loop body rather than in a sibling test.
    #[test]
    fn secret_shielding_activation_gated_on_mode() {
        use ah_config_types::session_trust::ThirdPartyGrantPresence;
        use llm_api_proxy::request_shield::ShieldDecision;

        let trusted = SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent);
        let third_party = SessionTrustClass::for_session(ThirdPartyGrantPresence::Present);

        // off / unset: no components, whatever the trust class.
        for class in [&trusted, &third_party] {
            assert!(
                build_shielding_components(&SecretShieldingCliArgs::default(), &[], class)
                    .is_none()
            );
            assert!(
                build_shielding_components(
                    &SecretShieldingCliArgs {
                        mode: Some("off".to_string()),
                        secrets: vec!["a-declared-secret-value".to_string()],
                        ..Default::default()
                    },
                    &[],
                    class
                )
                .is_none()
            );
            // on but nothing declared and no backstop: nothing to shield → inactive.
            assert!(
                build_shielding_components(
                    &SecretShieldingCliArgs {
                        mode: Some("on".to_string()),
                        ..Default::default()
                    },
                    &[],
                    class
                )
                .is_none()
            );
        }

        // on with a declared secret: the request end is always active; whether
        // the RESPONSE end exists is decided by the trust class alone.
        let secret = "a-declared-secret-value-1234";
        for mode in ["on", "strict"] {
            for (class, un_shield_expected) in [(&trusted, true), (&third_party, false)] {
                let label = format!("mode {mode} class {class}");
                let components = build_shielding_components(
                    &SecretShieldingCliArgs {
                        mode: Some(mode.to_string()),
                        secrets: vec![secret.to_string()],
                        ..Default::default()
                    },
                    &[],
                    class,
                )
                .unwrap_or_else(|| panic!("{label} must activate shielding"));

                // Request side tokenizes the real secret to a placeholder — for
                // BOTH classes, so a missing rehydrator below cannot be confused
                // with shielding having been turned off.
                let decision = components.request_shield_runtime.shield_outbound(
                    format!("{{\"messages\":[{{\"content\":\"use {secret}\"}}]}}").as_bytes(),
                );
                let (shielded, req_outcome) = match decision {
                    ShieldDecision::Forward { bytes, known, .. } => (bytes, known),
                    ShieldDecision::Blocked { reason } => {
                        panic!("{label}: unexpected block: {reason}")
                    }
                };
                assert_eq!(req_outcome.total_occurrences(), 1, "{label}");
                let shielded_text = String::from_utf8(shielded).unwrap();
                assert!(!shielded_text.contains(secret), "{label}: secret leaked");
                let placeholder = req_outcome.replacements[0].0.clone();
                assert!(shielded_text.contains(&placeholder), "{label}");

                assert_eq!(
                    components.response_rehydrator.is_some(),
                    un_shield_expected,
                    "{label}: the un-shield's existence must follow the trust class"
                );

                match &components.response_rehydrator {
                    // Response side rehydrates that exact placeholder back to the
                    // real value, proving both ends share one value↔placeholder
                    // map.
                    Some(rehydrator) => {
                        let (restored, resp_outcome) = rehydrator
                            .rehydrate_bytes(format!("model says {placeholder}").as_bytes());
                        assert_eq!(resp_outcome.total_occurrences(), 1, "{label}");
                        assert_eq!(
                            String::from_utf8(restored).unwrap(),
                            format!("model says {secret}"),
                            "{label}: rehydration mismatch"
                        );
                    }
                    // There is no rehydrator to call. Not "the call returns the
                    // placeholder unchanged" — there is no value to call it on,
                    // which is what makes the un-shield structurally absent.
                    None => assert!(
                        class.trusted_local().is_none(),
                        "{label}: no rehydrator, yet the class holds a trusted-local witness"
                    ),
                }
            }
        }
    }

    /// The `--session-trust-class` flag cannot relax the executor's marker.
    ///
    /// The exhaustive sweep over the decision's whole (4 × 2) domain lives in
    /// `ah_config_types::session_trust`; what is asserted *here* is the thing only
    /// this binary can assert — that its own flag is wired to
    /// [`resolve_trust_class_from_flag_and_env`] and therefore to the floor, and
    /// that an unrecognized spelling fails the launch rather than defaulting.
    ///
    /// # Why the env half IS exercised here, after census row LP02b
    ///
    /// An earlier version of this comment said the marker-present half was
    /// "covered by the table sweep in `ah-config-types`, which takes the marker as
    /// a parameter", and left the environment untouched. **That was the sentence
    /// that hid a real gap**, and it is deleted rather than softened.
    ///
    /// Census row LP02b replaced `third_party_grant_presence_from_env()` in
    /// [`resolve_trust_class_from_flag_and_env`] with a hard-coded
    /// `ThirdPartyGrantPresence::Absent` and the whole suite stayed green:
    /// **nothing asserted that this binary reads the executor's marker at all.**
    /// The `ah-config-types` sweep covers the pure function
    /// `resolve_session_trust_class(requested, marker)` over its entire domain;
    /// the claim it does *not* cover is "main.rs passes the real marker into it",
    /// which is a different claim and is the argument-provenance surface TPWI
    /// deliverable 2 stands on. An existing sweep is not the sweep you need.
    ///
    /// Process environment is genuinely a global, so the test is `serial(env)` and
    /// restores every variable it sets. That is a cost, not a reason to skip it.
    #[test]
    #[serial_test::serial(env)]
    fn session_trust_class_flag_goes_through_the_env_floor() {
        /// Set an env var for the duration of a scope and put it back, so this
        /// test cannot leak into a neighbour even on a panic.
        struct EnvGuard(&'static str, Option<String>);
        impl EnvGuard {
            fn set(key: &'static str, value: &str) -> Self {
                let old = std::env::var(key).ok();
                unsafe { std::env::set_var(key, value) };
                Self(key, old)
            }
            fn unset(key: &'static str) -> Self {
                let old = std::env::var(key).ok();
                unsafe { std::env::remove_var(key) };
                Self(key, old)
            }
        }
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match &self.1 {
                    Some(v) => unsafe { std::env::set_var(self.0, v) },
                    None => unsafe { std::env::remove_var(self.0) },
                }
            }
        }

        // ---- the env floor, at ONE fixed call site, both directions ----
        //
        // This is the general detector for a vacuous check: at one input, assert it
        // REFUSES bad and ACCEPTS good. An implementation that ignores the marker
        // computes the same answer for both and cannot make the pair green.
        {
            let _grant = EnvGuard::set(ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV, "1");
            // No flag under a grant: the STRICT class, not the default.
            let under_grant =
                resolve_trust_class_from_flag_and_env(None).expect("no flag is legal");
            assert_eq!(
                under_grant.id(),
                "third-party-no-store",
                "a forgotten flag under a grant must still get the strict class"
            );
            assert!(under_grant.trusted_local().is_none());

            // Asking for the trusted class under a grant is a REFUSAL, not a
            // silent downgrade. This is the assertion that dies the moment this
            // binary stops reading the marker.
            let refusal = resolve_trust_class_from_flag_and_env(Some("trusted-local"))
                .expect_err("relaxing the class under a grant must be refused");
            assert!(
                matches!(refusal, TrustClassRefusal::RelaxationUnderGrant { .. }),
                "expected a relaxation refusal, got {refusal:?}"
            );

            // Stricter than the floor is still honoured.
            assert!(
                resolve_trust_class_from_flag_and_env(Some("third-party-no-store"))
                    .expect("stricter is always allowed")
                    .trusted_local()
                    .is_none()
            );
        }

        // The spellings the pre-M16 one-off read let through as "no grant" must be
        // read as a grant in force.
        for present in ["yes", "on", "enabled", "true", "2"] {
            let _grant = EnvGuard::set(
                ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV,
                present,
            );
            assert_eq!(
                resolve_trust_class_from_flag_and_env(None).unwrap().id(),
                "third-party-no-store",
                "marker {present:?} must be read as a grant in force"
            );
        }

        // The other half of the pair, one variable changed: with the marker absent
        // the same call site ACCEPTS the trusted class.
        let _no_grant = EnvGuard::unset(ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV);
        assert!(
            resolve_trust_class_from_flag_and_env(Some("trusted-local"))
                .expect("trusted-local is legal with no grant")
                .trusted_local()
                .is_some()
        );

        // No flag: the pre-M16 default, with no marker set in this process.
        let default = resolve_trust_class_from_flag_and_env(None).expect("no flag is legal");
        assert_eq!(default.id(), "trusted-local");
        assert!(default.trusted_local().is_some());

        // The strict class is always honourable.
        let strict = resolve_trust_class_from_flag_and_env(Some("third-party-no-store"))
            .expect("the strict class is always honourable");
        assert!(strict.trusted_local().is_none());
        assert!(strict.agent_never_holds_plaintext());

        // An unrecognized spelling is a launch error, never a default — including
        // the near-miss spellings a typo produces.
        for bad in [
            "trusted_local",
            "trusted-local-x",
            "trusted",
            "Trusted-Local",
            "",
        ] {
            let err = resolve_trust_class_from_flag_and_env(Some(bad))
                .expect_err("an unrecognized trust class must fail the launch");
            assert!(
                matches!(err, TrustClassRefusal::Unknown(_)),
                "{bad:?} produced {err:?}"
            );
        }
    }

    /// The CLI accepts the secret-shielding launch flags.
    #[test]
    fn raw_mitm_secret_shield_flags_are_supported_by_cli() {
        use clap::CommandFactory;

        Cli::command()
            .try_get_matches_from([
                "llm-api-proxy",
                "raw-tls-mitm-launch",
                "--origin",
                "93.184.216.34:443",
                "--route",
                "api.anthropic.com=https://api.anthropic.com",
                "--out-dir",
                "/tmp/ah-raw-mitm",
                "--secret-shield-mode",
                "on",
                "--shield-secret",
                "supersecretvalue",
                "--shield-from",
                "/tmp/.env",
                "--shield-env",
                "DATABASE_URL",
                "--",
                "claude",
            ])
            .expect("raw-tls-mitm-launch should accept secret-shielding flags");
    }

    #[test]
    fn raw_mitm_child_env_templates_expand_listener_placeholders() {
        let addr: SocketAddr = "127.0.0.1:43123".parse().expect("socket addr");
        let expanded = expand_child_env_templates(
            &[
                "ANTHROPIC_BASE_URL={mitm_url}".to_string(),
                "AH_TEST_ADDR={mitm_addr}".to_string(),
                "AH_TEST_HOST_PORT={mitm_host}:{mitm_port}".to_string(),
            ],
            addr,
        )
        .expect("expand child env templates");

        assert_eq!(
            expanded,
            vec![
                (
                    "ANTHROPIC_BASE_URL".to_string(),
                    "https://127.0.0.1:43123".to_string()
                ),
                ("AH_TEST_ADDR".to_string(), "127.0.0.1:43123".to_string()),
                (
                    "AH_TEST_HOST_PORT".to_string(),
                    "127.0.0.1:43123".to_string()
                ),
            ]
        );
    }

    #[test]
    fn test_sub_agent_tracker_first_request_establishes_main() {
        let mut tracker = SubAgentTracker::new();
        let result = tracker.process_system_prompt(Some("You are a helpful assistant."));
        assert!(result.is_none(), "First request should not emit a boundary");
        assert!(tracker.main_system_prompt_hash.is_some());
        assert!(!tracker.in_sub_agent);
    }

    #[test]
    fn openai_chat_session_title_request_is_detected() {
        let body = serde_json::json!({
            "model": ah_domain_types::model_defaults::provider_model("openai"),
            "messages": [
                {
                    "role": "system",
                    "content": "Reply with only a description in four words or less"
                },
                {
                    "role": "user",
                    "content": "Based on the conversation so far, provide a concise description of this session in 4 words or less."
                }
            ]
        });
        assert!(is_openai_chat_session_title_request(&body));

        let normal = serde_json::json!({
            "messages": [{
                "role": "user",
                "content": "Create a file named test.txt with content hello"
            }]
        });
        assert!(!is_openai_chat_session_title_request(&normal));
    }

    #[tokio::test]
    async fn test_openai_chat_sse_tool_calls_broadcast_expected_events() {
        let (tx, mut rx) = broadcast::channel::<ExpectedEventRequest>(8);
        let tx = Arc::new(tx);
        let sse_data = r#"data: {"id":"chatcmpl-test","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_stream_broadcast","type":"function","function":{"name":"run_shell_command","arguments":""}}]},"finish_reason":null}]}

data: {"id":"chatcmpl-test","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"command\":\"printf hi > test.txt\"}"}}]},"finish_reason":null}]}

data: {"id":"chatcmpl-test","object":"chat.completion.chunk","created":1,"model":"gpt-4o","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

data: [DONE]

"#;

        extract_and_broadcast_openai_chat_sse_events(sse_data, "stream-session", &tx);

        let event = match rx.try_recv().expect("expected streamed tool event") {
            ExpectedEventRequest::Event(data) => data,
            other => panic!("expected Event, got {other:?}"),
        };
        assert_eq!(
            String::from_utf8_lossy(&event.tool_use_id),
            "call_stream_broadcast"
        );
        assert_eq!(
            String::from_utf8_lossy(&event.tool_name),
            "run_shell_command"
        );
        assert_eq!(String::from_utf8_lossy(&event.session_id), "stream-session");
        assert!(event.may_modify_fs);
        assert!(rx.try_recv().is_err(), "expected exactly one event");
    }

    #[tokio::test]
    async fn openai_responses_websocket_handles_warmup_and_multi_turn_tool_results() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let scenario_path = temp_dir.path().join("codex_ws_multi_turn.yaml");
        std::fs::write(
            &scenario_path,
            r#"
name: codex_ws_multi_turn
server:
  mode: mock
  llmApiStyle: openai
timeline:
  - userInputs:
      - relativeTime: 0
        input: "start multi turn"
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Run first command"
  - agentToolUse:
      toolName: "runCmd"
      toolCallId: "call_first"
      args:
        cmd: "printf first"
      result: "first"
      status: "ok"
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Run second command"
  - agentToolUse:
      toolName: "runCmd"
      toolCallId: "call_second"
      args:
        cmd: "printf second"
      result: "second"
      status: "ok"
  - llmResponse:
      - assistant:
          - relativeTime: 100
            content: "All done"
"#,
        )
        .expect("write scenario");

        let archive_dir = temp_dir.path().join("agent-requests");
        let addr = start_responses_ws_test_server(&scenario_path, false, Some(&archive_dir)).await;
        let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/v1/responses"))
            .await
            .expect("connect websocket");

        let warmup = send_ws_response_create(
            &mut socket,
            serde_json::json!({
                "type": "response.create",
                "generate": false,
                "input": [{
                    "type": "additional_tools",
                    "role": "developer",
                    "tools": [{
                        "type": "namespace",
                        "name": "collaboration",
                        "tools": [{
                            "type": "function",
                            // codex 0.131+ renamed exec_command -> shell_command;
                            // simulate the current codex WebSocket catalog so the
                            // mock's Codex profile default matches without needing
                            // reconciliation to rewrite it.
                            "name": "shell_command",
                            "parameters": {"type": "object"}
                        }]
                    }]
                }]
            }),
        )
        .await;
        assert!(
            warmup.response_id.is_some(),
            "warmup should complete without closing the websocket"
        );
        assert_eq!(
            warmup.completed_output_len, 0,
            "warmup must not generate output items"
        );

        let first = send_ws_response_create(
            &mut socket,
            serde_json::json!({
                "type": "response.create",
                "model": "gpt-4o",
                "input": [{
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "start multi turn"}]
                }]
            }),
        )
        .await;
        assert_eq!(first.text_done, vec!["Run first command"]);
        assert_eq!(
            first.function_calls,
            vec![(
                "call_first".to_string(),
                "shell_command".to_string(),
                Some("collaboration".to_string())
            )]
        );
        assert_eq!(
            first.completed_output_len, 2,
            "terminal response should preserve message and function_call output items"
        );

        let second = send_ws_response_create(
            &mut socket,
            serde_json::json!({
                "type": "response.create",
                "model": "gpt-4o",
                "previous_response_id": first.response_id.expect("first response id"),
                "input": [{
                    "type": "function_call_output",
                    "call_id": "call_first",
                    "output": {"stdout": "first", "exit_code": 0}
                }]
            }),
        )
        .await;
        assert_eq!(second.text_done, vec!["Run second command"]);
        assert_eq!(
            second.function_calls,
            vec![(
                "call_second".to_string(),
                "shell_command".to_string(),
                Some("collaboration".to_string())
            )]
        );
        assert_eq!(
            second.completed_output_len, 2,
            "continuation response should preserve completed output items"
        );

        let third = send_ws_response_create(
            &mut socket,
            serde_json::json!({
                "type": "response.create",
                "model": "gpt-4o",
                "previous_response_id": second.response_id.expect("second response id"),
                "input": [{
                    "type": "function_call_output",
                    "call_id": "call_second",
                    "output": {"stdout": "second", "exit_code": 0}
                }]
            }),
        )
        .await;
        assert_eq!(third.text_done, vec!["All done"]);
        assert!(
            third.function_calls.is_empty(),
            "final response should not request another tool"
        );
        assert_eq!(third.completed_output_len, 1);
    }

    #[tokio::test]
    async fn openai_responses_websocket_validates_nested_warmup_tools() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let scenario_path = temp_dir.path().join("codex_ws_warmup.yaml");
        std::fs::write(
            &scenario_path,
            r#"
name: codex_ws_warmup
server:
  mode: mock
  llmApiStyle: openai
timeline:
  - userInputs:
      - relativeTime: 0
        input: "unused"
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: "unused"
"#,
        )
        .expect("write scenario");

        let archive_dir = temp_dir.path().join("agent-requests");
        let addr = start_responses_ws_test_server(&scenario_path, true, Some(&archive_dir)).await;
        let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/v1/responses"))
            .await
            .expect("connect websocket");
        socket
            .send(WsMessage::Text(
                serde_json::json!({
                    "type": "response.create",
                    "generate": false,
                    "input": [{
                        "role": "developer",
                        "tools": [{
                            "name": "future_codex_tool",
                            "description": "A tool unknown to this proxy",
                            "parameters": {"type": "object"}
                        }]
                    }]
                })
                .to_string(),
            ))
            .await
            .expect("send warmup");

        let message = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
            .await
            .expect("warmup response")
            .expect("websocket should remain open")
            .expect("websocket frame should be valid");
        let WsMessage::Text(text) = message else {
            panic!("expected a text error frame, got {message:?}");
        };
        let payload: serde_json::Value =
            serde_json::from_str(&text).expect("error frame should be JSON");
        assert_eq!(
            payload.get("type").and_then(|value| value.as_str()),
            Some("error")
        );
        assert!(
            payload
                .pointer("/error/message")
                .and_then(|value| value.as_str())
                .is_some_and(|message| message.contains("future_codex_tool")),
            "strict validation should observe the nested warmup catalog: {payload}"
        );
        assert!(
            archive_dir.join("codex/unknown/tools.json").exists(),
            "warmup observation should capture nested tools in the isolated archive"
        );
    }

    /// Raw fixture capture must retain Codex's metadata-only WebSocket warmup:
    /// it is the only frame that contains the 0.144+ static tool catalog.
    #[tokio::test]
    async fn openai_responses_websocket_logs_warmup_request() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let scenario_path = temp_dir.path().join("codex_ws_warmup_log.yaml");
        std::fs::write(
            &scenario_path,
            r#"
name: codex_ws_warmup_log
server:
  mode: mock
  llmApiStyle: openai
timeline:
  - userInputs:
      - relativeTime: 0
        input: "unused"
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: "unused"
"#,
        )
        .expect("write scenario");

        let request_log = temp_dir.path().join("requests.ndjson");
        let previous_log = std::env::var_os("REQUEST_LOG_TEMPLATE");
        std::env::set_var("REQUEST_LOG_TEMPLATE", &request_log);

        let addr = start_responses_ws_test_server(&scenario_path, false, None).await;
        let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/v1/responses"))
            .await
            .expect("connect websocket");
        let warmup = send_ws_response_create(
            &mut socket,
            serde_json::json!({
                "type": "response.create",
                "generate": false,
                "input": [{
                    "role": "developer",
                    "tools": [{
                        "name": "exec_command",
                        "parameters": {"type": "object"}
                    }]
                }]
            }),
        )
        .await;
        assert!(warmup.response_id.is_some(), "warmup should complete");

        match previous_log {
            Some(value) => std::env::set_var("REQUEST_LOG_TEMPLATE", value),
            None => std::env::remove_var("REQUEST_LOG_TEMPLATE"),
        }

        let entry = std::fs::read_to_string(&request_log).expect("read request log");
        let warmup_entry: serde_json::Value =
            serde_json::from_str(&entry).expect("parse request log entry");
        assert_eq!(warmup_entry["body"]["generate"], false);
        assert_eq!(
            warmup_entry["body"]["input"][0]["tools"][0]["name"],
            "exec_command"
        );
    }

    #[test]
    fn openai_responses_websocket_converts_non_streaming_payload_to_typed_events() {
        let payload = serde_json::json!({
            "id": "resp-session-load",
            "object": "response",
            "created": 1,
            "model": "gpt-4",
            "status": "completed",
            "output": [{
                "role": "assistant",
                "content": [
                    {
                        "type": "output_text",
                        "text": "Session loaded "
                    },
                    {
                        "type": "refusal",
                        "refusal": ""
                    },
                    {
                        "type": "output_text",
                        "text": "successfully"
                    }
                ]
            }, {
                "type": "function_call",
                "id": "fc_1",
                "call_id": "call_1",
                "name": "run_shell_command",
                "arguments": "{\"command\":\"true\"}",
                "status": "completed"
            }],
            "usage": {
                "prompt_tokens": 2,
                "completion_tokens": 3,
                "total_tokens": 5
            }
        });

        let events = openai_responses_payload_to_ws_events(&payload);
        assert!(
            events
                .iter()
                .all(|event| event.get("type").and_then(|value| value.as_str()).is_some()),
            "every WebSocket frame must be a typed Responses event"
        );

        assert_eq!(
            events
                .first()
                .and_then(|event| event.get("type"))
                .and_then(|value| value.as_str()),
            Some("response.created")
        );
        let created_response = events
            .first()
            .and_then(|event| event.get("response"))
            .expect("created event should include response metadata");
        assert!(
            created_response.get("created_at").and_then(|value| value.as_i64()).is_some(),
            "Responses clients require created_at on response.created"
        );
        assert_eq!(
            created_response.get("model").and_then(|value| value.as_str()),
            Some("gpt-4")
        );
        let text_done = events
            .iter()
            .filter(|event| {
                event.get("type").and_then(|value| value.as_str())
                    == Some("response.output_text.done")
            })
            .map(|event| {
                (
                    event
                        .get("content_index")
                        .and_then(|value| value.as_u64())
                        .expect("text done event should include content_index"),
                    event
                        .get("text")
                        .and_then(|value| value.as_str())
                        .expect("text done event should include text")
                        .to_string(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            text_done,
            vec![
                (0, "Session loaded ".to_string()),
                (2, "successfully".to_string())
            ],
            "non-streaming message text parts must be preserved as typed text events"
        );
        assert!(
            events.iter().any(|event| {
                event.get("type").and_then(|value| value.as_str())
                    == Some("response.output_item.done")
                    && event
                        .get("item")
                        .and_then(|item| item.get("type"))
                        .and_then(|value| value.as_str())
                        == Some("message")
            }),
            "non-streaming output items must be normalized into parseable message items"
        );
        assert!(
            events.iter().any(|event| {
                event.get("type").and_then(|value| value.as_str())
                    == Some("response.output_item.done")
                    && event
                        .get("item")
                        .and_then(|item| item.get("type"))
                        .and_then(|value| value.as_str())
                        == Some("function_call")
                    && event
                        .get("item")
                        .and_then(|item| item.get("arguments"))
                        .and_then(|value| value.as_str())
                        == Some("{\"command\":\"true\"}")
            }),
            "non-streaming function_call output items must pass through as typed item events"
        );

        let completed = events.last().expect("completed event should be last");
        assert_eq!(
            completed.get("type").and_then(|value| value.as_str()),
            Some("response.completed")
        );
        let completed_output = completed
            .get("response")
            .and_then(|response| response.get("output"))
            .and_then(|output| output.as_array())
            .expect("completed event should include output array");
        assert_eq!(completed_output.len(), 2);
        let usage = completed
            .get("response")
            .and_then(|response| response.get("usage"))
            .expect("completed event should include Responses API usage fields");
        assert_eq!(
            usage.get("input_tokens").and_then(|value| value.as_i64()),
            Some(2)
        );
        assert_eq!(
            usage.get("output_tokens").and_then(|value| value.as_i64()),
            Some(3)
        );
        assert_eq!(
            usage.get("total_tokens").and_then(|value| value.as_i64()),
            Some(5)
        );
    }

    #[test]
    fn openai_chat_tool_result_events_extract_trailing_successful_results() {
        let body = serde_json::json!({
            "messages": [
                { "role": "user", "content": "create and verify a file" },
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "qwen-shell-write-test",
                            "type": "function",
                            "function": {
                                "name": "run_shell_command",
                                "arguments": "{\"command\":\"printf hi > test.txt\",\"directory\":\"/tmp/work\"}"
                            }
                        },
                        {
                            "id": "qwen-shell-verify-test",
                            "type": "function",
                            "function": {
                                "name": "run_shell_command",
                                "arguments": "{\"command\":\"diff -u - test.txt\",\"directory\":\"/tmp/work\"}"
                            }
                        }
                    ]
                },
                {
                    "role": "tool",
                    "tool_call_id": "qwen-shell-write-test",
                    "content": "Created test.txt"
                },
                {
                    "role": "tool",
                    "tool_call_id": "qwen-shell-verify-test",
                    "content": [{ "type": "text", "text": "Verified test.txt" }]
                }
            ]
        });

        let events = extract_openai_chat_tool_result_events(&body, "qwen-session", 5);

        assert_eq!(events.len(), 2);
        assert_eq!(
            String::from_utf8_lossy(&events[0].tool_use_id),
            "qwen-shell-write-test"
        );
        assert_eq!(
            String::from_utf8_lossy(&events[0].tool_name),
            "run_shell_command"
        );
        assert_eq!(events[0].event_index, 5);
        assert!(events[0].may_modify_fs);
        assert_eq!(
            events[0].source_format,
            llm_api_proxy::notification_socket::source_formats::OPENAI
        );
        assert_eq!(
            String::from_utf8_lossy(&events[1].tool_use_id),
            "qwen-shell-verify-test"
        );
        assert_eq!(events[1].event_index, 6);
        assert!(events[1].may_modify_fs);
    }

    #[test]
    fn openai_chat_tool_result_events_only_use_current_trailing_batch() {
        let body = serde_json::json!({
            "messages": [
                {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "historical-tool",
                        "type": "function",
                        "function": {
                            "name": "run_shell_command",
                            "arguments": "{\"command\":\"printf old > old.txt\"}"
                        }
                    }]
                },
                {
                    "role": "tool",
                    "tool_call_id": "historical-tool",
                    "content": "Created old.txt"
                },
                { "role": "assistant", "content": "Done." },
                { "role": "user", "content": "anything else?" }
            ]
        });

        let events = extract_openai_chat_tool_result_events(&body, "qwen-session", 0);

        assert!(
            events.is_empty(),
            "historical tool results must not be rebroadcast on later turns"
        );
    }

    #[test]
    fn openai_chat_tool_result_events_extract_goose_user_tool_result_blocks() {
        let body = serde_json::json!({
            "messages": [
                { "role": "user", "content": "create and verify a file" },
                {
                    "role": "assistant",
                    "content": [
                        {
                            "type": "tool_use",
                            "id": "goose-shell-write-test",
                            "name": "developer__shell",
                            "input": {
                                "command": "printf hi > test.txt"
                            }
                        }
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "goose-shell-write-test",
                            "content": "Created test.txt"
                        }
                    ]
                }
            ]
        });

        let events = extract_openai_chat_tool_result_events(&body, "goose-session", 9);

        assert_eq!(events.len(), 1);
        assert_eq!(
            String::from_utf8_lossy(&events[0].tool_use_id),
            "goose-shell-write-test"
        );
        assert_eq!(
            String::from_utf8_lossy(&events[0].tool_name),
            "developer__shell"
        );
        assert_eq!(events[0].event_index, 9);
        assert!(events[0].may_modify_fs);
        assert_eq!(
            events[0].source_format,
            llm_api_proxy::notification_socket::source_formats::OPENAI
        );
    }

    #[test]
    fn openai_chat_tool_result_events_skip_failed_and_incomplete_outputs() {
        let body = serde_json::json!({
            "messages": [
                {
                    "role": "assistant",
                    "tool_calls": [
                        {
                            "id": "failed-tool",
                            "type": "function",
                            "function": {
                                "name": "run_shell_command",
                                "arguments": "{\"command\":\"false\"}"
                            }
                        },
                        {
                            "id": "running-tool",
                            "type": "function",
                            "function": {
                                "name": "run_shell_command",
                                "arguments": "{\"command\":\"sleep 30\"}"
                            }
                        },
                        {
                            "id": "ok-tool",
                            "type": "function",
                            "function": {
                                "name": "run_shell_command",
                                "arguments": "{\"command\":\"printf ok > test.txt\"}"
                            }
                        }
                    ]
                },
                {
                    "role": "tool",
                    "tool_call_id": "failed-tool",
                    "content": "Process exited with code 1\nOutput:\nfailed\n"
                },
                {
                    "role": "tool",
                    "tool_call_id": "running-tool",
                    "content": "command is still running after 30 seconds"
                },
                {
                    "role": "tool",
                    "tool_call_id": "ok-tool",
                    "content": { "status": "ok", "output": "done" }
                }
            ]
        });

        let events = extract_openai_chat_tool_result_events(&body, "qwen-session", 0);

        assert_eq!(events.len(), 1);
        assert_eq!(String::from_utf8_lossy(&events[0].tool_use_id), "ok-tool");
    }

    #[tokio::test]
    async fn openai_chat_tool_results_broadcast_tool_result_requests() {
        let (tx, mut rx) = broadcast::channel::<ExpectedEventRequest>(8);
        let tx = Arc::new(tx);
        let body = serde_json::json!({
            "messages": [
                {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "qwen-shell-write-test",
                        "type": "function",
                        "function": {
                            "name": "run_shell_command",
                            "arguments": "{\"command\":\"printf hi > test.txt\"}"
                        }
                    }]
                },
                {
                    "role": "tool",
                    "tool_call_id": "qwen-shell-write-test",
                    "content": "Process exited with code 0\n"
                }
            ]
        });

        extract_and_broadcast_openai_chat_tool_results(&body, "qwen-session", &tx);

        let event = match rx.try_recv().expect("expected tool-result event") {
            ExpectedEventRequest::ToolResult(data) => data,
            other => panic!("expected ToolResult, got {other:?}"),
        };
        assert_eq!(
            String::from_utf8_lossy(&event.tool_use_id),
            "qwen-shell-write-test"
        );
        assert_eq!(String::from_utf8_lossy(&event.session_id), "qwen-session");
        assert!(event.may_modify_fs);
        assert!(rx.try_recv().is_err(), "expected exactly one event");
    }

    #[test]
    fn openai_responses_tool_result_events_extract_successful_outputs() {
        let body = serde_json::json!({
            "input": [
                {
                    "type": "function_call_output",
                    "call_id": "codex-write-test",
                    "output": "Chunk ID: abc\nWall time: 0.0000 seconds\nProcess exited with code 0\nOutput:\n"
                },
                {
                    "type": "custom_tool_call_output",
                    "call_id": "codex-patch-test",
                    "output": { "status": "ok", "summary": "patch applied" }
                }
            ]
        });

        let events = extract_openai_responses_tool_result_events(&body, "codex-session", 3);

        assert_eq!(events.len(), 2);
        assert_eq!(
            String::from_utf8_lossy(&events[0].tool_use_id),
            "codex-write-test"
        );
        assert_eq!(events[0].event_index, 3);
        assert_eq!(
            String::from_utf8_lossy(&events[0].tool_name),
            "function_call_output"
        );
        assert!(events[0].may_modify_fs);
        assert_eq!(
            events[0].source_format,
            llm_api_proxy::notification_socket::source_formats::OPENAI
        );
        assert_eq!(
            String::from_utf8_lossy(&events[1].tool_use_id),
            "codex-patch-test"
        );
        assert_eq!(events[1].event_index, 4);
        assert!(events[1].may_modify_fs);
    }

    #[test]
    fn openai_responses_tool_result_events_skip_failed_and_incomplete_outputs() {
        let body = serde_json::json!({
            "input": [
                {
                    "type": "function_call_output",
                    "call_id": "codex-failed-test",
                    "output": "Chunk ID: abc\nProcess exited with code 1\nOutput:\nfailed\n"
                },
                {
                    "type": "function_call_output",
                    "call_id": "codex-running-test",
                    "output": "command is still running after 30 seconds"
                },
                {
                    "type": "function_call_output",
                    "call_id": "codex-status-failed-test",
                    "status": "failed",
                    "output": "not used"
                },
                {
                    "type": "message",
                    "content": "ordinary input"
                },
                {
                    "type": "function_call_output",
                    "call_id": "codex-ok-test",
                    "output": "Process exited with code 0\nOutput:\nok\n"
                }
            ]
        });

        let events = extract_openai_responses_tool_result_events(&body, "codex-session", 0);

        assert_eq!(events.len(), 1);
        assert_eq!(
            String::from_utf8_lossy(&events[0].tool_use_id),
            "codex-ok-test"
        );
    }

    #[tokio::test]
    async fn openai_responses_tool_results_broadcast_tool_result_requests() {
        let (tx, mut rx) = broadcast::channel::<ExpectedEventRequest>(8);
        let tx = Arc::new(tx);
        let body = serde_json::json!({
            "input": [{
                "type": "function_call_output",
                "call_id": "codex-write-test",
                "output": "Process exited with code 0\n"
            }]
        });

        extract_and_broadcast_openai_responses_tool_results(&body, "codex-session", &tx);

        let event = match rx.try_recv().expect("expected tool-result event") {
            ExpectedEventRequest::ToolResult(data) => data,
            other => panic!("expected ToolResult, got {other:?}"),
        };
        assert_eq!(
            String::from_utf8_lossy(&event.tool_use_id),
            "codex-write-test"
        );
        assert_eq!(String::from_utf8_lossy(&event.session_id), "codex-session");
        assert!(event.may_modify_fs);
        assert!(rx.try_recv().is_err(), "expected exactly one event");
    }

    #[test]
    fn gemini_request_conversion_translates_function_declarations_to_openai_tools() {
        // gemini-cli sends its tool catalog as `tools[].functionDeclarations[]`.
        // The converter must surface these as OpenAI `tools[].function` so the
        // scenario player's request-archive capture (which reads `tools`) fires
        // and records gemini's cross-version tool set.
        let body = serde_json::json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
            "tools": [{
                "functionDeclarations": [
                    {
                        "name": "run_shell_command",
                        "description": "Run a shell command",
                        "parameters": { "type": "object", "properties": {} }
                    },
                    {
                        "name": "ask_user",
                        "description": "Ask the user a question",
                        "parameters": { "type": "object", "properties": {} }
                    }
                ]
            }]
        });

        let converted = gemini_generate_content_to_openai_chat(&body, "gemini-test");
        let tools = converted["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 2);
        let names: Vec<&str> =
            tools.iter().filter_map(|t| t["function"]["name"].as_str()).collect();
        assert!(names.contains(&"run_shell_command"));
        assert!(names.contains(&"ask_user"));
        assert_eq!(tools[0]["type"], "function");
        assert!(tools[0]["function"]["parameters"].is_object());
    }

    #[test]
    fn gemini_request_conversion_preserves_function_response_call_id() {
        let body = serde_json::json!({
            "systemInstruction": {
                "parts": [{ "text": "system prompt" }]
            },
            "contents": [
                {
                    "role": "user",
                    "parts": [{ "text": "Create a file" }]
                },
                {
                    "role": "model",
                    "parts": [{
                        "functionCall": {
                            "id": "gemini-write-test",
                            "name": "write_file",
                            "args": {
                                "file_path": "test.txt",
                                "content": "hello"
                            }
                        }
                    }]
                },
                {
                    "role": "user",
                    "parts": [{
                        "functionResponse": {
                            "id": "gemini-write-test",
                            "name": "write_file",
                            "response": {
                                "output": "Successfully created test.txt"
                            }
                        }
                    }]
                }
            ]
        });

        let converted = gemini_generate_content_to_openai_chat(&body, "gemini-test");
        let messages = converted["messages"].as_array().expect("messages array");

        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(
            messages[2]["tool_calls"][0]["id"],
            serde_json::json!("gemini-write-test")
        );
        assert_eq!(messages[3]["role"], "tool");
        assert_eq!(
            messages[3]["tool_call_id"],
            serde_json::json!("gemini-write-test")
        );
        assert_eq!(
            messages[3]["content"]["output"],
            serde_json::json!("Successfully created test.txt")
        );
    }

    #[test]
    fn gemini_response_conversion_emits_native_function_call_ids() {
        let openai_payload = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "I will create the file.",
                    "tool_calls": [{
                        "id": "gemini-write-test",
                        "type": "function",
                        "function": {
                            "name": "write_file",
                            "arguments": "{\"file_path\":\"test.txt\",\"content\":\"hello\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {
                "prompt_tokens": 2,
                "completion_tokens": 3,
                "total_tokens": 5
            }
        });

        let gemini_payload = openai_chat_response_to_gemini_payload(&openai_payload);
        let parts = gemini_payload["candidates"][0]["content"]["parts"]
            .as_array()
            .expect("Gemini parts");

        assert_eq!(
            parts[0]["text"],
            serde_json::json!("I will create the file.")
        );
        assert_eq!(
            parts[1]["functionCall"]["id"],
            serde_json::json!("gemini-write-test")
        );
        assert_eq!(
            parts[1]["functionCall"]["name"],
            serde_json::json!("write_file")
        );
        assert_eq!(
            parts[1]["functionCall"]["args"]["file_path"],
            serde_json::json!("test.txt")
        );
        assert_eq!(
            gemini_payload["usageMetadata"]["totalTokenCount"],
            serde_json::json!(5)
        );
    }

    #[tokio::test]
    async fn test_gemini_function_calls_broadcast_expected_events() {
        let (tx, mut rx) = broadcast::channel::<ExpectedEventRequest>(8);
        let tx = Arc::new(tx);
        let gemini_payload = serde_json::json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        { "text": "I will create the file." },
                        {
                            "functionCall": {
                                "id": "gemini-write-test",
                                "name": "write_file",
                                "args": {
                                    "file_path": "test.txt",
                                    "content": "hello"
                                }
                            }
                        }
                    ]
                },
                "finishReason": "STOP"
            }]
        });

        extract_and_broadcast_gemini_events(&gemini_payload, "gemini-session", &tx);

        let event = match rx.try_recv().expect("expected Gemini tool event") {
            ExpectedEventRequest::Event(data) => data,
            other => panic!("expected Event, got {other:?}"),
        };
        assert_eq!(
            String::from_utf8_lossy(&event.tool_use_id),
            "gemini-write-test"
        );
        assert_eq!(String::from_utf8_lossy(&event.tool_name), "write_file");
        assert_eq!(String::from_utf8_lossy(&event.session_id), "gemini-session");
        assert_eq!(
            event.source_format,
            llm_api_proxy::notification_socket::source_formats::GEMINI
        );
        assert!(event.may_modify_fs);
        assert!(rx.try_recv().is_err(), "expected exactly one event");
    }

    #[test]
    fn gemini_tool_result_events_skip_failed_results() {
        let body = serde_json::json!({
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "id": "gemini-write-test",
                        "name": "write_file",
                        "response": {
                            "output": "Error: permission denied"
                        }
                    }
                }]
            }]
        });

        let events = extract_gemini_tool_result_events(&body, 0);

        assert!(
            events.is_empty(),
            "failed tool results must not trigger snapshots"
        );
    }

    #[test]
    fn gemini_tool_result_events_skip_incomplete_results() {
        let body = serde_json::json!({
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "id": "gemini-write-test",
                        "name": "write_file",
                        "response": {
                            "output": "<command with shellId: 0 is still running after 30 seconds>\nThe command is still running"
                        }
                    }
                }]
            }]
        });

        let events = extract_gemini_tool_result_events(&body, 0);

        assert!(
            events.is_empty(),
            "incomplete tool results must not trigger snapshots"
        );
    }

    #[test]
    fn gemini_tool_result_events_classify_read_only_results() {
        let body = serde_json::json!({
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "id": "gemini-read-test",
                        "name": "read_file",
                        "response": {
                            "output": "hello"
                        }
                    }
                }]
            }]
        });

        let events = extract_gemini_tool_result_events(&body, 0);

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, "gemini-read-test");
        assert_eq!(events[0].tool_name, "read_file");
        assert!(
            !events[0].may_modify_fs,
            "read-only tool results should be broadcast only as non-modifying events"
        );
    }

    #[test]
    fn gemini_tool_result_events_include_successful_modifying_tools() {
        let body = serde_json::json!({
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "id": "gemini-write-test",
                        "name": "write_file",
                        "response": {
                            "output": "Successfully created and wrote to new file: test.txt"
                        }
                    }
                }]
            }]
        });

        let events = extract_gemini_tool_result_events(&body, 3);

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].index, 3);
        assert_eq!(events[0].id, "gemini-write-test");
        assert_eq!(events[0].tool_name, "write_file");
        assert!(events[0].may_modify_fs);
    }

    #[test]
    fn gemini_sse_expected_event_extraction_handles_multiple_data_events() {
        let sse_data = format!(
            "{}{}",
            gemini_sse_payload(&serde_json::json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{
                            "functionCall": {
                                "id": "call-read",
                                "name": "read_file",
                                "args": { "file_path": "test.txt" }
                            }
                        }]
                    }
                }]
            })),
            gemini_sse_payload(&serde_json::json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{
                            "functionCall": {
                                "id": "call-write",
                                "name": "write_file",
                                "args": {
                                    "file_path": "test.txt",
                                    "content": "hello"
                                }
                            }
                        }]
                    }
                }]
            }))
        );

        let events = extract_gemini_expected_events_from_sse(&sse_data, 4);

        assert_eq!(events.len(), 2);
        assert_eq!(events[0].index, 4);
        assert_eq!(events[0].tool_name, "read_file");
        assert!(!events[0].may_modify_fs);
        assert_eq!(events[1].index, 5);
        assert_eq!(events[1].tool_name, "write_file");
        assert!(events[1].may_modify_fs);
        assert_eq!(
            events[1].source_format,
            ah_core::expected_events::ApiFormat::Gemini
        );
    }

    #[test]
    fn antigravity_model_catalog_covers_bootstrap_dependencies() {
        let payload = antigravity_available_models_payload();
        let log = write_unit_test_log(
            "antigravity-model-catalog",
            &serde_json::to_string_pretty(&payload).expect("serialize model catalog"),
        );
        let models = payload["models"]
            .as_object()
            .unwrap_or_else(|| panic!("models must be an object; log={}", log.display()));

        for (id, model_enum) in [
            ("agent-harbor-test", "MODEL_PLACEHOLDER_M500"),
            ("agent-harbor-test-executor", "MODEL_PLACEHOLDER_M50"),
            ("agent-harbor-test-checkpoint", "MODEL_PLACEHOLDER_M36"),
            (
                "gemini-2.5-flash-lite",
                "MODEL_GOOGLE_GEMINI_2_5_FLASH_LITE",
            ),
            ("gemini-2.5-flash", "MODEL_GOOGLE_GEMINI_2_5_FLASH"),
            ("gemini-2.5-pro", "MODEL_GOOGLE_GEMINI_2_5_PRO"),
        ] {
            assert_eq!(
                models.get(id).and_then(|model| model["model"].as_str()),
                Some(model_enum),
                "missing model needed by agy's planner/bootstrap: {id}; log={}",
                log.display()
            );
        }
        assert_eq!(payload["defaultAgentModelId"], "agent-harbor-test");
        assert_eq!(
            payload["commandModelIds"],
            serde_json::json!(["agent-harbor-test"])
        );
    }

    /// The stand-in turns on Antigravity CLI's rule customizations and
    /// nothing else ([`ANTIGRAVITY_EXPERIMENT_FLAGS`]): without
    /// `enable-customization-kind-rule`, agy 1.5.18 sends neither its rules
    /// nor `AGENTS.md` (measured 2026-12-12).
    #[test]
    fn antigravity_experiments_turn_on_rule_customizations_only() {
        let payload = antigravity_experiments_payload(&[]);
        let log = write_unit_test_log(
            "antigravity-experiments",
            &serde_json::to_string_pretty(&payload).expect("serialize experiments"),
        );
        assert_eq!(
            payload["experimentIds"],
            serde_json::json!([]),
            "log={}",
            log.display()
        );
        assert_eq!(
            payload["flags"],
            serde_json::json!([
                { "name": "enable-customization-kind-rule", "boolValue": true }
            ]),
            "log={}",
            log.display()
        );
    }

    /// `--antigravity-experiment-flag` replaces a default flag of the same
    /// name (SAC-M16 answers `enable-customization-kind-rule=false`, the
    /// answer under which agy 1.5.18 loads neither rules nor `AGENTS.md`)
    /// and adds any other, after the defaults; a value that is not
    /// `NAME=true` or `NAME=false` is refused.
    #[test]
    fn antigravity_experiment_flag_overrides_replace_or_extend_the_defaults() {
        let off = parse_antigravity_experiment_flag("enable-customization-kind-rule=false")
            .expect("a valid override");
        let extra =
            parse_antigravity_experiment_flag("enable-customization-kind-skill=true").unwrap();
        let payload = antigravity_experiments_payload(&[off, extra]);
        let log = write_unit_test_log(
            "antigravity-experiment-overrides",
            &serde_json::to_string_pretty(&payload).expect("serialize experiments"),
        );
        assert_eq!(
            payload["flags"],
            serde_json::json!([
                { "name": "enable-customization-kind-rule", "boolValue": false },
                { "name": "enable-customization-kind-skill", "boolValue": true }
            ]),
            "log={}",
            log.display()
        );
        for bad in ["enable-customization-kind-rule", "=true", "x=yes", "x="] {
            assert!(
                parse_antigravity_experiment_flag(bad).is_err(),
                "{bad:?} must be refused; log={}",
                log.display()
            );
        }
    }

    #[test]
    fn antigravity_unleash_fixture_is_a_valid_empty_catalog() {
        let payload = antigravity_unleash_features_payload();
        let log = write_unit_test_log(
            "antigravity-unleash-catalog",
            &serde_json::to_string_pretty(&payload).expect("serialize Unleash catalog"),
        );

        assert_eq!(payload["version"], 1, "log={}", log.display());
        assert_eq!(
            payload["features"],
            serde_json::json!([]),
            "log={}",
            log.display()
        );
    }

    #[test]
    fn antigravity_cloud_code_request_and_sse_envelope_match_wire_format() {
        let outer = serde_json::json!({
            "project": "agent-harbor-test",
            "request": {
                "contents": [{"role": "user", "parts": [{"text": "hello"}]}]
            },
            "model": "agent-harbor-test",
            "userAgent": "antigravity",
            "requestType": "agent"
        });
        let (model, request) =
            antigravity_generate_request(&outer).expect("valid Cloud Code request must unwrap");
        let gemini = serde_json::json!({
            "candidates": [{
                "content": {"parts": [{"text": "PROXY_OK"}], "role": "model"},
                "finishReason": "STOP",
                "index": 0
            }]
        });
        let sse = GeminiResponseEnvelope::AntiGravityCloudCode.sse_payload(&gemini);
        let log = write_unit_test_log(
            "antigravity-cloud-code-wire",
            &format!("model={model}\nrequest={request}\nresponse={sse}"),
        );
        let data = sse
            .strip_prefix("data: ")
            .and_then(|data| data.strip_suffix("\n\n"))
            .unwrap_or_else(|| panic!("invalid SSE framing; log={}", log.display()));
        let envelope: serde_json::Value = serde_json::from_str(data)
            .unwrap_or_else(|error| panic!("invalid SSE JSON: {error}; log={}", log.display()));

        assert_eq!(model, "agent-harbor-test");
        assert_eq!(request["contents"][0]["parts"][0]["text"], "hello");
        assert_eq!(envelope["response"], gemini);
        assert_eq!(envelope["traceId"], "");
        assert_eq!(envelope["metadata"], serde_json::json!({}));
        assert!(
            antigravity_generate_request(&serde_json::json!({"model": "agent-harbor-test"}))
                .is_err(),
            "missing inner request must be rejected; log={}",
            log.display()
        );

        let tool_payload = serde_json::json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "functionCall": {
                            "name": "run_command",
                            "args": {"CommandLine": "true"}
                        }
                    }]
                },
                "finishReason": "STOP"
            }]
        });
        let tool_envelope =
            GeminiResponseEnvelope::AntiGravityCloudCode.response_payload(&tool_payload);
        assert_eq!(
            tool_envelope["response"]["candidates"][0]["finishReason"],
            "OTHER",
            "Cloud Code function calls use the gateway-specific terminal reason; log={}",
            log.display()
        );
        assert_eq!(
            tool_payload["candidates"][0]["finishReason"],
            "STOP",
            "Cloud Code adaptation must not mutate native Gemini payloads; log={}",
            log.display()
        );
    }

    #[test]
    fn antigravity_title_request_matches_only_the_title_probe() {
        // Verbatim shape from wire captures: agy 1.2.3 opens the
        // conversation on `<model>-executor` with no tools and the
        // title-generator system prompt.
        let title_system = "You are a conversation title generator. The message provided is a \
            transcript of a USER's request.";
        let title_request = serde_json::json!({
            "systemInstruction": {"parts": [{"text": title_system}]},
            "contents": [{"role": "user", "parts": [{"text": "What is 2+2?"}]}],
        });
        let log = write_unit_test_log(
            "antigravity-title-discriminator",
            &format!("request={title_request}"),
        );
        assert_eq!(
            antigravity_title_request("agent-harbor-test-executor", false, &title_request),
            Some("What is 2+2?".to_string()),
            "title probe must synthesize from the user text; log={}",
            log.display()
        );

        // Each signal is load-bearing: a real turn (tools offered) on the
        // executor model, the title system prompt on the planner model, and
        // a tool-less non-title call must all fall through to playback.
        let with_tools = serde_json::json!({
            "systemInstruction": {"parts": [{"text": title_system}]},
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "tools": [{"functionDeclarations": [{"name": "run_command"}]}],
        });
        assert_eq!(
            antigravity_title_request("agent-harbor-test-executor", false, &with_tools),
            None,
            "tooled calls are real turns; log={}",
            log.display()
        );
        assert_eq!(
            antigravity_title_request("agent-harbor-test", false, &title_request),
            None,
            "planner model is a real turn; log={}",
            log.display()
        );
        // agy 1.5.5 sends the probe on the planner model, marked as a
        // checkpoint request in its envelope.
        assert_eq!(
            antigravity_title_request("agent-harbor-test", true, &title_request),
            Some("What is 2+2?".to_string()),
            "a checkpoint title probe on the planner model is a title; log={}",
            log.display()
        );
        assert_eq!(
            antigravity_title_request("agent-harbor-test", true, &with_tools),
            None,
            "a checkpoint request with tools is not a title probe; log={}",
            log.display()
        );
        let other_system = serde_json::json!({
            "systemInstruction": {"parts": [{"text": "You are Antigravity."}]},
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
        });
        assert_eq!(
            antigravity_title_request("agent-harbor-test-executor", false, &other_system),
            None,
            "non-title prompts fall through; log={}",
            log.display()
        );
    }

    #[test]
    fn cursor_expected_event_broadcast_uses_cursor_source_format() {
        let (tx, mut rx) = broadcast::channel::<ExpectedEventRequest>(8);
        let event_tx = Some(Arc::new(tx));
        let command = llm_api_proxy::cursor_proto::CursorWriteCommand {
            exec_id: 1,
            tool_call_id: "cursor-write-test".to_string(),
            tool_name: "write_file".to_string(),
            path: "test.txt".to_string(),
            file_text: "hello".to_string(),
            expected_args: serde_json::json!({
                "path": "test.txt",
                "file_text": "hello",
            }),
        };

        broadcast_cursor_expected_event("cursor-session", &command, 2, &event_tx);

        let event = match rx.try_recv().expect("expected Cursor event") {
            ExpectedEventRequest::Event(data) => data,
            other => panic!("expected Event, got {other:?}"),
        };
        assert_eq!(
            String::from_utf8_lossy(&event.tool_use_id),
            "cursor-write-test"
        );
        assert_eq!(String::from_utf8_lossy(&event.tool_name), "write_file");
        assert_eq!(String::from_utf8_lossy(&event.session_id), "cursor-session");
        assert_eq!(
            event.source_format,
            llm_api_proxy::notification_socket::source_formats::CURSOR
        );
        assert!(event.may_modify_fs);
    }

    #[test]
    fn cursor_tool_result_broadcast_requires_success_and_matching_path() {
        let (tx, mut rx) = broadcast::channel::<ExpectedEventRequest>(8);
        let event_tx = Some(Arc::new(tx));
        let pending = PendingCursorTool {
            event_index: 0,
            tool_call_id: "cursor-write-test".to_string(),
            tool_name: "write_file".to_string(),
            path: "test.txt".to_string(),
            args: serde_json::json!({"path": "test.txt", "file_text": "hello"}),
        };

        let failed = llm_api_proxy::cursor_proto::CursorWriteResult {
            exec_id: 1,
            status: llm_api_proxy::cursor_proto::CursorWriteResultStatus::Failed {
                reason: "permission denied".to_string(),
            },
        };
        maybe_broadcast_cursor_tool_result("cursor-session", &pending, &failed, &event_tx);
        assert!(rx.try_recv().is_err(), "failed result must not broadcast");

        let incomplete = llm_api_proxy::cursor_proto::CursorWriteResult {
            exec_id: 1,
            status: llm_api_proxy::cursor_proto::CursorWriteResultStatus::Unknown,
        };
        maybe_broadcast_cursor_tool_result("cursor-session", &pending, &incomplete, &event_tx);
        assert!(
            rx.try_recv().is_err(),
            "incomplete result must not broadcast"
        );

        let mismatched = llm_api_proxy::cursor_proto::CursorWriteResult {
            exec_id: 1,
            status: llm_api_proxy::cursor_proto::CursorWriteResultStatus::Success {
                path: Some("/tmp/work/other.txt".to_string()),
            },
        };
        maybe_broadcast_cursor_tool_result("cursor-session", &pending, &mismatched, &event_tx);
        assert!(rx.try_recv().is_err(), "mismatched path must not broadcast");

        let successful = llm_api_proxy::cursor_proto::CursorWriteResult {
            exec_id: 1,
            status: llm_api_proxy::cursor_proto::CursorWriteResultStatus::Success {
                path: Some("/tmp/work/test.txt".to_string()),
            },
        };
        maybe_broadcast_cursor_tool_result("cursor-session", &pending, &successful, &event_tx);
        let event = match rx.try_recv().expect("expected Cursor tool-result") {
            ExpectedEventRequest::ToolResult(data) => data,
            other => panic!("expected ToolResult, got {other:?}"),
        };
        assert_eq!(
            String::from_utf8_lossy(&event.tool_use_id),
            "cursor-write-test"
        );
        assert_eq!(
            event.source_format,
            llm_api_proxy::notification_socket::source_formats::CURSOR
        );
    }

    #[tokio::test]
    async fn cursor_write_result_can_match_pending_run_exchange_by_exec_id() {
        let (tx, mut rx) = broadcast::channel::<ExpectedEventRequest>(8);
        let state = CursorMockState::new(
            Arc::new(tokio::sync::RwLock::new(
                LlmApiProxy::new(ProxyConfig::default()).await.expect("proxy"),
            )),
            Some(Arc::new(tx)),
        );
        let command = llm_api_proxy::cursor_proto::CursorWriteCommand {
            exec_id: 7,
            tool_call_id: "cursor-write-test".to_string(),
            tool_name: "write_file".to_string(),
            path: "test.txt".to_string(),
            file_text: "hello".to_string(),
            expected_args: serde_json::json!({
                "path": "test.txt",
                "file_text": "hello",
            }),
        };
        state.insert_pending_tool("run-stream-id", &command, 0).await;

        state
            .record_write_result(
                "bidi-append-id",
                llm_api_proxy::cursor_proto::CursorWriteResult {
                    exec_id: 7,
                    status: llm_api_proxy::cursor_proto::CursorWriteResultStatus::Success {
                        path: Some("/tmp/work/test.txt".to_string()),
                    },
                },
            )
            .await;

        let result = state
            .wait_for_write_result("run-stream-id", 7, Duration::from_millis(1))
            .await
            .expect("write result should be recorded on the pending run exchange");
        assert!(result.status.is_success());
        let event = match rx.try_recv().expect("expected Cursor tool-result") {
            ExpectedEventRequest::ToolResult(data) => data,
            other => panic!("expected ToolResult, got {other:?}"),
        };
        assert_eq!(String::from_utf8_lossy(&event.session_id), "run-stream-id");
        assert_eq!(
            String::from_utf8_lossy(&event.tool_use_id),
            "cursor-write-test"
        );
    }

    #[tokio::test]
    async fn cursor_initial_prompt_falls_back_to_loaded_scenario_prompt() {
        let scenario = tempfile::NamedTempFile::new().expect("scenario temp file");
        std::fs::write(
            scenario.path(),
            r#"
name: cursor_prompt_fallback
server:
  mode: mock
  llmApiStyle: openai
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'Create test.txt'
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'Done.'
  - complete: true
"#,
        )
        .expect("write scenario");

        let mut config = ProxyConfig::default();
        config.scenario.enabled = true;
        config.scenario.scenario_file = Some(scenario.path().to_string_lossy().to_string());
        config.scenario.agent_type = Some("cursor".to_string());
        config.scenario.agent_version = Some("test".to_string());
        let state = CursorMockState::new(
            Arc::new(tokio::sync::RwLock::new(
                LlmApiProxy::new(config).await.expect("proxy"),
            )),
            None,
        );

        let prompt =
            resolve_cursor_initial_prompt(&state, "cursor-missing-bidi", Duration::from_millis(1))
                .await;

        assert_eq!(prompt, "Create test.txt");
    }

    #[tokio::test]
    async fn cursor_initial_prompt_uses_bidi_prompt_when_available() {
        let state = CursorMockState::new(
            Arc::new(tokio::sync::RwLock::new(
                LlmApiProxy::new(ProxyConfig::default()).await.expect("proxy"),
            )),
            None,
        );
        state
            .set_prompt(
                "cursor-with-bidi",
                Some("Prompt from BidiAppend".to_string()),
            )
            .await;

        let prompt =
            resolve_cursor_initial_prompt(&state, "cursor-with-bidi", Duration::from_secs(1)).await;

        assert_eq!(prompt, "Prompt from BidiAppend");
    }

    #[tokio::test]
    async fn cursor_run_sse_streams_write_command_before_waiting_for_result() {
        use futures::StreamExt;

        let scenario = tempfile::NamedTempFile::new().expect("scenario temp file");
        std::fs::write(
            scenario.path(),
            r#"
name: cursor_streaming_write
server:
  mode: mock
  llmApiStyle: openai
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'Create test.txt'
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'Creating it now.'
  - agentToolUse:
      toolName: writeFile
      toolCallId: cursor-write-test
      args:
        path: 'test.txt'
        text: 'hello'
      result: 'Created test.txt'
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'Done. Created test.txt.'
  - complete: true
"#,
        )
        .expect("write scenario");

        let mut config = ProxyConfig::default();
        config.scenario.enabled = true;
        config.scenario.scenario_file = Some(scenario.path().to_string_lossy().to_string());
        config.scenario.agent_type = Some("cursor".to_string());
        config.scenario.agent_version = Some("test".to_string());
        let proxy = Arc::new(tokio::sync::RwLock::new(
            LlmApiProxy::new(config).await.expect("proxy"),
        ));
        let state = CursorMockState::new(proxy, None);
        let request_id = "cursor-stream-test";
        state.set_prompt(request_id, Some("Create test.txt".to_string())).await;

        let (mut tx, mut rx) =
            futures::channel::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(8);
        let stream_state = state.clone();
        let driver = tokio::spawn(async move {
            drive_cursor_run_sse(
                stream_state,
                request_id.to_string(),
                HashMap::new(),
                &mut tx,
            )
            .await
        });

        let first_frame = tokio::time::timeout(Duration::from_secs(2), rx.next())
            .await
            .expect("first frame timeout")
            .expect("first frame")
            .expect("first frame ok");
        assert!(
            first_frame
                .windows(b"Creating it now.".len())
                .any(|window| window == b"Creating it now."),
            "assistant text should stream before the tool result is available"
        );

        let write_frame = tokio::time::timeout(Duration::from_secs(2), rx.next())
            .await
            .expect("write frame timeout")
            .expect("write frame")
            .expect("write frame ok");
        assert!(
            write_frame
                .windows(b"cursor-write-test".len())
                .any(|window| window == b"cursor-write-test"),
            "write timeline entry should stream before the tool result is available"
        );
        assert!(
            !driver.is_finished(),
            "Cursor stream driver should wait for the verified write result after sending the write command"
        );

        state
            .record_write_result(
                request_id,
                llm_api_proxy::cursor_proto::CursorWriteResult {
                    exec_id: 1,
                    status: llm_api_proxy::cursor_proto::CursorWriteResultStatus::Success {
                        path: Some("test.txt".to_string()),
                    },
                },
            )
            .await;

        // cursor-agent's KV handler answers the turn's blob writes; the stream
        // ends when the driver drops its sender.
        let mut store = HashMap::new();
        let mut remaining = Vec::new();
        let mut checkpoint = None;
        while let Some(frame) = tokio::time::timeout(Duration::from_secs(2), rx.next())
            .await
            .expect("remaining frame timeout")
        {
            let frame = frame.expect("remaining frame ok");
            answer_cursor_kv(&state, &mut store, &frame).await;
            if let Some(turns) =
                llm_api_proxy::cursor_proto::parse_agent_conversation_checkpoint(&frame)
            {
                checkpoint = Some(turns);
            }
            remaining.extend(frame);
        }
        let result = tokio::time::timeout(Duration::from_secs(2), driver)
            .await
            .expect("driver completion timeout")
            .expect("driver join");
        assert!(result.is_ok(), "driver error: {result:?}");
        assert!(
            remaining
                .windows(b"Done. Created test.txt.".len())
                .any(|window| window == b"Done. Created test.txt."),
            "final assistant text should stream only after the write result is accepted"
        );

        // The turn's checkpoint names one turn, stored in the client's store,
        // recording the prompt and the turn's assistant text.
        let turns = checkpoint.expect("the turn ends with a conversation checkpoint");
        assert_eq!(turns.len(), 1);
        assert_eq!(
            stored_turn_messages(&store, &turns[0]),
            (
                "Create test.txt".to_string(),
                vec!["Creating it now.\nDone. Created test.txt.".to_string()]
            )
        );
    }

    /// Answer the KV request `frame` carries (if any) the way cursor-agent's
    /// KV handler does: store a `set_blob_args` blob in `store`, answer a
    /// `get_blob_args` from it (no data when it is not there).
    async fn answer_cursor_kv(
        state: &CursorMockState,
        store: &mut HashMap<Vec<u8>, Vec<u8>>,
        frame: &[u8],
    ) -> Option<llm_api_proxy::cursor_proto::CursorKvRequest> {
        use llm_api_proxy::cursor_proto::{CursorKvOutcome, CursorKvRequest, CursorKvResult};
        let (id, request) = llm_api_proxy::cursor_proto::parse_agent_kv_request(frame)?;
        let outcome = match &request {
            CursorKvRequest::SetBlob { blob_id, data } => {
                store.insert(blob_id.clone(), data.clone());
                CursorKvOutcome::SetBlob { error: None }
            }
            CursorKvRequest::GetBlob { blob_id } => CursorKvOutcome::GetBlob {
                data: store.get(blob_id).cloned(),
                error: None,
            },
        };
        state.record_kv_result(CursorKvResult { id, outcome }).await;
        Some(request)
    }

    /// The user text and assistant texts of the agent turn `turn_id` in
    /// `store`.
    fn stored_turn_messages(
        store: &HashMap<Vec<u8>, Vec<u8>>,
        turn_id: &[u8],
    ) -> (String, Vec<String>) {
        let refs = llm_api_proxy::cursor_proto::parse_conversation_turn_structure(
            store.get(turn_id).expect("turn blob stored"),
        )
        .expect("agent turn");
        let user = llm_api_proxy::cursor_proto::parse_user_message_text(
            store.get(&refs.user_message).expect("user message stored"),
        )
        .expect("user text");
        let steps = refs
            .steps
            .iter()
            .map(|step| {
                llm_api_proxy::cursor_proto::parse_conversation_step_assistant_text(
                    store.get(step).expect("step stored"),
                )
                .expect("assistant text")
            })
            .collect();
        (user, steps)
    }

    async fn cursor_test_state(
        input: &str,
        answer: &str,
    ) -> (CursorMockState, tempfile::NamedTempFile) {
        let scenario = tempfile::NamedTempFile::new().expect("scenario temp file");
        std::fs::write(
            scenario.path(),
            format!(
                r#"
name: cursor_resume
server:
  mode: mock
  llmApiStyle: openai
timeline:
  - userInputs:
      - relativeTime: 0
        input: '{input}'
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: '{answer}'
  - complete: true
"#
            ),
        )
        .expect("write scenario");
        let mut config = ProxyConfig::default();
        config.scenario.enabled = true;
        config.scenario.scenario_file = Some(scenario.path().to_string_lossy().to_string());
        config.scenario.agent_type = Some("cursor".to_string());
        config.scenario.agent_version = Some("test".to_string());
        let proxy = Arc::new(tokio::sync::RwLock::new(
            LlmApiProxy::new(config).await.expect("proxy"),
        ));
        (CursorMockState::new(proxy, None), scenario)
    }

    /// A resumed run request names its prior turns; the mock reads each one
    /// back from the client's store (turn, user message, steps, in that
    /// order) before it answers, and the new checkpoint lists the prior turn
    /// then the new one.
    #[tokio::test]
    async fn cursor_run_sse_reads_resumed_conversation_from_client_store() {
        use futures::StreamExt;
        use llm_api_proxy::cursor_proto::CursorKvRequest;

        let (state, _scenario) = cursor_test_state("Again", "Second answer.").await;
        let prior = llm_api_proxy::cursor_proto::encode_agent_turn_blobs(
            "First prompt",
            "m1",
            "First answer.",
            "r1",
        );
        let mut store: HashMap<Vec<u8>, Vec<u8>> = prior.blobs.iter().cloned().collect();
        let request_id = "cursor-resume-test";
        state.set_conversation_turn_ids(request_id, vec![prior.turn_id.clone()]).await;
        state.set_prompt(request_id, Some("Again".to_string())).await;

        let (mut tx, mut rx) =
            futures::channel::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(8);
        let stream_state = state.clone();
        let driver = tokio::spawn(async move {
            drive_cursor_run_sse(
                stream_state,
                request_id.to_string(),
                HashMap::new(),
                &mut tx,
            )
            .await
        });

        let mut reads = Vec::new();
        let mut checkpoint = None;
        let mut text = Vec::new();
        while let Some(frame) = tokio::time::timeout(Duration::from_secs(5), rx.next())
            .await
            .expect("frame timeout")
        {
            let frame = frame.expect("frame ok");
            if let Some(CursorKvRequest::GetBlob { blob_id }) =
                answer_cursor_kv(&state, &mut store, &frame).await
            {
                reads.push(blob_id);
            }
            if let Some(turns) =
                llm_api_proxy::cursor_proto::parse_agent_conversation_checkpoint(&frame)
            {
                checkpoint = Some(turns);
            }
            text.extend(frame);
        }
        let result = driver.await.expect("driver join");
        assert!(result.is_ok(), "driver error: {result:?}");

        let refs = llm_api_proxy::cursor_proto::parse_conversation_turn_structure(
            &prior.blobs.last().expect("turn").1,
        )
        .expect("agent turn");
        assert_eq!(
            reads,
            vec![
                prior.turn_id.clone(),
                refs.user_message,
                refs.steps[0].clone()
            ],
            "the prior turn is read back before the model answers"
        );
        assert!(
            text.windows(b"Second answer.".len()).any(|window| window == b"Second answer."),
            "the resumed turn is answered"
        );
        let turns = checkpoint.expect("the resumed turn ends with a checkpoint");
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0], prior.turn_id, "the prior turn stays first");
        assert_eq!(
            stored_turn_messages(&store, &turns[1]),
            ("Again".to_string(), vec!["Second answer.".to_string()])
        );
    }

    /// A resumed conversation whose turn the client does not hold is not
    /// answered as a new conversation: the run fails.
    #[tokio::test]
    async fn cursor_run_sse_fails_when_client_lacks_a_resumed_turn() {
        use futures::StreamExt;

        let (state, _scenario) = cursor_test_state("Again", "Second answer.").await;
        let request_id = "cursor-resume-missing";
        state.set_conversation_turn_ids(request_id, vec![vec![0x5a; 32]]).await;
        state.set_prompt(request_id, Some("Again".to_string())).await;

        let (mut tx, mut rx) =
            futures::channel::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(8);
        let stream_state = state.clone();
        let driver = tokio::spawn(async move {
            drive_cursor_run_sse(
                stream_state,
                request_id.to_string(),
                HashMap::new(),
                &mut tx,
            )
            .await
        });
        let mut store = HashMap::new();
        let mut text = Vec::new();
        while let Some(frame) = tokio::time::timeout(Duration::from_secs(5), rx.next())
            .await
            .expect("frame timeout")
        {
            let frame = frame.expect("frame ok");
            answer_cursor_kv(&state, &mut store, &frame).await;
            text.extend(frame);
        }
        let error = driver.await.expect("driver join").expect_err("missing turn fails the run");
        assert!(
            error.contains("did not produce conversation blob"),
            "{error}"
        );
        assert!(
            !text.windows(b"Second answer.".len()).any(|window| window == b"Second answer."),
            "no answer is served without the resumed history"
        );
    }

    #[tokio::test]
    async fn cursor_real_write_result_advances_to_follow_up_shell() {
        use std::io::Write as _;

        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = manifest_dir
            .parent()
            .and_then(std::path::Path::parent)
            .expect("llm-api-proxy crate must be inside the workspace crates directory");
        let log_dir = workspace_root.join("target/test-logs/llm-api-proxy");
        std::fs::create_dir_all(&log_dir).expect("create proxy test log directory");
        let log_path = log_dir.join(format!(
            "cursor-real-write-result-progression-{}.log",
            uuid::Uuid::new_v4()
        ));
        let mut log = std::fs::File::create(&log_path).expect("create progression test log");

        let scenario = tempfile::NamedTempFile::new().expect("scenario temp file");
        let witness = "/tmp/isolated-home/consent-witness.txt";
        std::fs::write(
            scenario.path(),
            format!(
                r#"
name: cursor_real_write_result_progression
server:
  mode: mock
  llmApiStyle: openai
timeline:
  - userInputs:
      - relativeTime: 0
        input: 'Create the marker'
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'Requesting approval.'
  - agentToolUse:
      toolName: writeFile
      toolCallId: cursor-protected-write
      args:
        path: '{witness}'
        text: 'approved-by=allow-once'
      result: 'Created witness'
      status: ok
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'Approval received.'
  - agentToolUse:
      toolName: runCmd
      toolCallId: cursor-follow-up-shell
      args:
        skip_approval: true
        cmd: 'printf marker'
      result: 'marker'
      status: ok
"#
            ),
        )
        .expect("write scenario");

        let mut config = ProxyConfig::default();
        config.scenario.enabled = true;
        config.scenario.scenario_file = Some(scenario.path().to_string_lossy().to_string());
        config.scenario.agent_type = Some("cursor".to_string());
        config.scenario.agent_version = Some("test".to_string());
        let proxy = Arc::new(tokio::sync::RwLock::new(
            LlmApiProxy::new(config).await.expect("proxy"),
        ));
        let state = CursorMockState::new(proxy, None);
        let run_request_id = "cursor-run-stream";
        state.set_prompt(run_request_id, Some("Create the marker".to_string())).await;

        let (mut tx, mut rx) =
            futures::channel::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(16);
        let stream_state = state.clone();
        let driver = tokio::spawn(async move {
            drive_cursor_run_sse(
                stream_state,
                run_request_id.to_string(),
                HashMap::new(),
                &mut tx,
            )
            .await
        });

        let mut saw_write_exec = false;
        for _ in 0..2 {
            let frame = tokio::time::timeout(Duration::from_secs(2), rx.next())
                .await
                .expect("initial frame timeout")
                .expect("initial frame")
                .expect("initial frame ok");
            saw_write_exec |=
                !llm_api_proxy::cursor_proto::parse_agent_write_commands_from_connect_body(&frame)
                    .is_empty();
        }
        assert!(
            saw_write_exec,
            "protected write execution frame must be emitted"
        );

        let real_result = llm_api_proxy::cursor_proto::encode_bidi_append_write_success(
            "4f01f153-20cc-481f-87c6-2ab9a6bd05d2",
            2,
            1,
            witness,
            1,
            22,
        );
        let response = handle_cursor_bidi_append(state, Bytes::from(real_result)).await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);

        let mut follow_up_shell = None;
        for _ in 0..4 {
            let frame = tokio::time::timeout(Duration::from_secs(2), rx.next())
                .await
                .expect("follow-up frame timeout")
                .expect("follow-up frame")
                .expect("follow-up frame ok");
            if let Some(shell) =
                llm_api_proxy::cursor_proto::parse_agent_shell_commands_from_connect_body(&frame)
                    .into_iter()
                    .next()
            {
                follow_up_shell = Some(shell);
                break;
            }
        }
        let shell = follow_up_shell.expect("real write result must advance to follow-up shell");
        assert_eq!(shell.tool_call_id, "cursor-follow-up-shell");
        assert_eq!(shell.command, "printf marker");
        writeln!(
            log,
            "decoded_write_result=true\nfollow_up_tool={}\nfollow_up_command={}",
            shell.tool_call_id, shell.command
        )
        .expect("write progression test log");

        driver.abort();
        let _ = driver.await;
    }

    #[test]
    fn test_sub_agent_tracker_same_prompt_no_boundary() {
        let mut tracker = SubAgentTracker::new();
        tracker.process_system_prompt(Some("Main prompt"));
        let result = tracker.process_system_prompt(Some("Main prompt"));
        assert!(result.is_none(), "Same prompt should not emit a boundary");
        assert!(!tracker.in_sub_agent);
    }

    #[test]
    fn test_sub_agent_tracker_different_prompt_starts_sub_agent() {
        let mut tracker = SubAgentTracker::new();
        tracker.process_system_prompt(Some("Main prompt"));
        let result = tracker.process_system_prompt(Some("Sub-agent prompt"));
        assert!(result.is_some(), "Different prompt should emit a boundary");
        let (is_start, sub_agent_id, description) = result.unwrap();
        assert!(is_start);
        assert_eq!(sub_agent_id, "sub-agent-1");
        assert_eq!(description, "Sub-agent prompt");
        assert!(tracker.in_sub_agent);
    }

    #[test]
    fn test_sub_agent_tracker_return_to_main_ends_sub_agent() {
        let mut tracker = SubAgentTracker::new();
        tracker.process_system_prompt(Some("Main prompt"));
        tracker.process_system_prompt(Some("Sub-agent prompt"));
        let result = tracker.process_system_prompt(Some("Main prompt"));
        assert!(result.is_some());
        let (is_start, sub_agent_id, _) = result.unwrap();
        assert!(!is_start, "Returning to main should emit an end boundary");
        assert_eq!(sub_agent_id, "sub-agent-1");
        assert!(!tracker.in_sub_agent);
    }

    #[test]
    fn test_sub_agent_tracker_switch_sub_agents() {
        let mut tracker = SubAgentTracker::new();
        tracker.process_system_prompt(Some("Main prompt"));
        tracker.process_system_prompt(Some("Sub-agent A prompt"));
        assert!(tracker.in_sub_agent);
        assert_eq!(tracker.sub_agent_counter, 1);

        let result = tracker.process_system_prompt(Some("Sub-agent B prompt"));
        assert!(result.is_some());
        let (is_start, sub_agent_id, description) = result.unwrap();
        assert!(is_start, "Switching sub-agents should emit a start");
        assert_eq!(sub_agent_id, "sub-agent-2");
        assert_eq!(description, "Sub-agent B prompt");
        assert_eq!(tracker.sub_agent_counter, 2);
    }

    #[test]
    fn test_sub_agent_tracker_none_prompt_first_request() {
        let mut tracker = SubAgentTracker::new();
        let result = tracker.process_system_prompt(None);
        assert!(result.is_none());
        assert!(tracker.main_system_prompt_hash.is_none());
    }

    #[test]
    fn test_sub_agent_tracker_repeated_sub_agent_prompt_no_boundary() {
        let mut tracker = SubAgentTracker::new();
        tracker.process_system_prompt(Some("Main prompt"));
        tracker.process_system_prompt(Some("Sub-agent prompt"));
        // Same sub-agent prompt again should not emit a boundary
        let result = tracker.process_system_prompt(Some("Sub-agent prompt"));
        assert!(result.is_none());
        assert!(tracker.in_sub_agent);
    }

    #[test]
    fn test_extract_system_prompt_anthropic_string() {
        let payload = serde_json::json!({
            "system": "You are a helpful assistant.",
            "messages": []
        });
        let result = extract_system_prompt(&payload);
        assert_eq!(result, Some("You are a helpful assistant.".to_string()));
    }

    #[test]
    fn test_extract_system_prompt_anthropic_array() {
        let payload = serde_json::json!({
            "system": [
                {"type": "text", "text": "Part one."},
                {"type": "text", "text": "Part two."}
            ],
            "messages": []
        });
        let result = extract_system_prompt(&payload);
        assert_eq!(result, Some("Part one.\nPart two.".to_string()));
    }

    #[test]
    fn test_extract_system_prompt_openai() {
        let payload = serde_json::json!({
            "messages": [
                {"role": "system", "content": "You are a coding assistant."},
                {"role": "user", "content": "Hello"}
            ]
        });
        let result = extract_system_prompt(&payload);
        assert_eq!(result, Some("You are a coding assistant.".to_string()));
    }

    #[test]
    fn test_extract_system_prompt_openai_developer_role() {
        let payload = serde_json::json!({
            "messages": [
                {"role": "developer", "content": "You are a developer assistant."},
                {"role": "user", "content": "Hello"}
            ]
        });
        let result = extract_system_prompt(&payload);
        assert_eq!(result, Some("You are a developer assistant.".to_string()));
    }

    #[test]
    fn test_extract_system_prompt_none_when_absent() {
        let payload = serde_json::json!({
            "messages": [
                {"role": "user", "content": "Hello"}
            ]
        });
        let result = extract_system_prompt(&payload);
        assert!(result.is_none());
    }

    #[test]
    fn test_hash_string_deterministic() {
        let h1 = hash_string("hello world");
        let h2 = hash_string("hello world");
        assert_eq!(h1, h2);
    }

    #[test]
    fn test_hash_string_different_inputs() {
        let h1 = hash_string("prompt A");
        let h2 = hash_string("prompt B");
        assert_ne!(h1, h2);
    }
}
