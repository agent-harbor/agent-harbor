// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An ACP client that hosts a parent session and forks it **inside the same
//! agent process** with `session/fork`.
//!
//! `session/fork` is an unstable ACP method
//! (<https://agentclientprotocol.com/rfds/session-fork>), advertised as
//! `agentCapabilities.sessionCapabilities.fork`. Support is uneven, which is
//! why this host both reads the capability and **probes** the method:
//!
//! | Agent (version)         | Advertises `fork` | Serves `session/fork`        |
//! | ----------------------- | ----------------- | ---------------------------- |
//! | goose 1.50.1            | no                | yes                          |
//! | claude-code-acp 0.52.0  | yes               | yes                          |
//! | codex-acp 0.13.0        | no                | no (`-32601` Method not found) |
//!
//! (Measured 2026-10-11; `e2e_agent_fork_acp_capability_probe` keeps it true.)
//!
//! The probe is side-effect free: it forks a session ID that does not exist.
//! An agent without the method answers "Method not found"; an agent with it
//! answers some other error (goose: "Resource not found"), which proves the
//! method is routed without creating anything.
//!
//! The host differs from [`crate::acp_session::AcpAgentSession`] in being a
//! **multi-session** client: the parent and each of its forks are separate ACP
//! sessions on one connection, with concurrent `session/prompt` requests
//! correlated by JSON-RPC ID and `session/update` notifications routed by
//! `sessionId`. It serves no client capabilities (`fs`, `terminal`), and it
//! cancels every permission request: a fork answers a question, and nothing
//! about answering one authorises it to act.
//!
//! ## When a turn's reply is complete
//!
//! ACP ends a prompt turn with the `session/prompt` response, and every
//! `session/update` of the turn precedes it on the wire
//! (<https://agentclientprotocol.com/protocol/prompt-turn>: the lifecycle sends
//! updates throughout the turn and the response last, and a cancelled turn
//! "MUST" send its pending updates "before responding to the `session/prompt`
//! request"). For a conforming agent the reply is therefore exactly the
//! `agent_message_chunk` updates queued when the response arrives.
//!
//! opencode before 1.18.14 does not conform (1.14.31, the version the Agent
//! Harbor dev shell pins, included). Its ACP adapter relays text deltas from a
//! separate event-stream loop that fetches the whole message over its local
//! HTTP server before forwarding each delta, while `prompt` returns as soon as
//! its own HTTP prompt call does, without waiting for that loop
//! (`packages/opencode/src/acp/agent.ts` at tag `v1.14.31`:
//! `runEventSubscription` / the `"message.part.delta"` case of `handleEvent`,
//! and `prompt`; at `v1.17.9` the same split is `prompt` in `src/acp/service.ts`
//! and `handlePartDelta` in `src/acp/event.ts`). The tail of an answer can then
//! reach the client after the response: in a traced failing run of
//! `e2e_agent_fork_acp_capability_probe`, the deltas `F` and `OR` of a fork's
//! `FORK-ANSWER-oc` preceded the response and `K` followed it. Release
//! `v1.18.14` fixed the ordering: `prompt` runs inside `runUntilIdle`
//! (`src/acp/event.ts`), which answers only once the same loop has handled the
//! session's `session.status` idle event, queued after the turn's deltas.
//!
//! In the affected releases no message from opencode marks the end of a
//! reply's deltas, and nothing an ACP client can send is ordered after them:
//! the loop forwards only model-driven events (text and reasoning deltas, tool
//! parts, permission requests), the `usage_update` is sent by `prompt` itself,
//! and the history replays of `session/load` and `session/fork` are sent by
//! their request handlers, not by the loop. So for those releases the host
//! keeps collecting the session's updates after the response until the
//! session has been silent for [`OUT_OF_BAND_SETTLE_QUIET`] (see
//! [`late_update_quiet_window`]). Conforming agents, and opencode from
//! 1.18.14, keep the exact rule, with no added latency. The limit of the
//! mitigation is recorded in `specs/3rd-Party-Agents/OpenCode.md`, "Turn
//! Completion Over ACP".

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::time::Instant;

use super::jsonrpc::{Dialect, JsonRpcPeer, METHOD_NOT_FOUND, PeerError, RpcError};
use super::{ForkPointError, TurnOutcome, drain_matching};
use crate::agent_init::AcpAgentCapabilities;

/// The session ID the fork probe asks to fork. It names no session, so an
/// agent that serves `session/fork` refuses it without creating anything.
pub const FORK_PROBE_SESSION_ID: &str = "ah-fork-capability-probe-nonexistent-session";

/// How long a session must stay silent after its `session/prompt` response
/// before the reply of an agent that relays updates out of band (opencode, see
/// the module documentation) is taken as complete.
///
/// opencode forwards each delta after one round trip to its local HTTP server;
/// the largest gap between two deltas of one reply measured across fifteen runs
/// of `e2e_agent_fork_acp_capability_probe` was 86 ms. One second leaves an
/// order of magnitude of headroom for a loaded host, and is paid once per turn
/// and only by such agents.
pub const OUT_OF_BAND_SETTLE_QUIET: Duration = Duration::from_secs(1);

/// The `agentInfo.name` opencode reports in its `initialize` response
/// (`packages/opencode/src/acp/agent.ts`, `initialize`, at tag `v1.14.31`; the
/// same name at `v1.19.0`).
const OPENCODE_AGENT_NAME: &str = "OpenCode";

/// The first opencode release whose `session/prompt` response follows the
/// turn's updates: `runUntilIdle` in `packages/opencode/src/acp/event.ts` is
/// present at tag `v1.18.14` and absent at `v1.18.13`.
const OPENCODE_IN_ORDER_SINCE: (u64, u64, u64) = (1, 18, 14);

/// For an agent whose `session/update`s can follow its `session/prompt`
/// response, how long the host waits for the session to fall silent after the
/// response; `None` for an agent that orders its updates before the response,
/// as ACP requires.
///
/// Keyed on `agentInfo` because the defect is in the adapter's code, not in
/// anything it advertises: opencode releases before
/// [`OPENCODE_IN_ORDER_SINCE`] are waited for (see the module documentation).
/// An opencode whose version is not a plain `MAJOR.MINOR.PATCH` release is
/// waited for too, since a source build reports `local` and a pre-release may
/// predate the fix: the wait costs only latency, where a missed tail costs the
/// answer.
pub fn late_update_quiet_window(
    agent_name: Option<&str>,
    agent_version: Option<&str>,
) -> Option<Duration> {
    if agent_name != Some(OPENCODE_AGENT_NAME) {
        return None;
    }
    match agent_version.and_then(release_version) {
        Some(version) if version >= OPENCODE_IN_ORDER_SINCE => None,
        _ => Some(OUT_OF_BAND_SETTLE_QUIET),
    }
}

/// `version` as `(major, minor, patch)` when it is a plain release number such
/// as `1.14.31` (a leading `v` allowed), and `None` for anything else,
/// pre-releases and build metadata included.
fn release_version(version: &str) -> Option<(u64, u64, u64)> {
    let numbers = version
        .strip_prefix('v')
        .unwrap_or(version)
        .split('.')
        .map(|part| {
            // `u64::from_str` accepts a leading `+`; a release number does not.
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            part.parse::<u64>().ok()
        })
        .collect::<Option<Vec<_>>>()?;
    match numbers[..] {
        [major, minor, patch] => Some((major, minor, patch)),
        _ => None,
    }
}

/// How to launch the agent an [`AcpForkHost`] drives.
#[derive(Debug, Clone)]
pub struct AcpHostConfig {
    /// The agent binary.
    pub program: PathBuf,
    /// Its arguments (`["acp"]` for goose).
    pub args: Vec<String>,
    /// Environment variables to set.
    pub env: Vec<(String, String)>,
    /// Environment variables to remove from the inherited environment, before
    /// [`Self::env`] is set. Names, not strings: a server's launch removes
    /// every name its allow-list refuses, one that is not UTF-8 too.
    pub env_remove: Vec<std::ffi::OsString>,
    /// The process working directory (the parent's working directory).
    pub working_dir: PathBuf,
    /// Where the agent's stderr is appended.
    pub stderr_log: Option<PathBuf>,
    /// Deadline for one request, including a whole prompt turn.
    pub request_timeout: Duration,
}

/// Whether an ACP agent serves `session/fork`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpForkSupport {
    /// Advertised in `sessionCapabilities.fork`.
    Advertised,
    /// Not advertised, but the probe reached the method.
    ServedUnadvertised,
    /// Not advertised, and the probe got "Method not found".
    Unsupported,
}

impl AcpForkSupport {
    /// Whether `session/fork` can be used.
    pub fn is_supported(self) -> bool {
        !matches!(self, Self::Unsupported)
    }
}

/// Per-session turn bookkeeping, used to fork at the latest completed turn.
#[derive(Debug, Clone, Default)]
struct SessionTurns {
    /// When the prompt currently in flight was sent, if one is.
    in_flight_since: Option<SystemTime>,
    /// When the last turn completed.
    last_completed_at: Option<SystemTime>,
    /// The session's model, as the agent last reported it
    /// (`models.currentModelId` of `session/new` or `session/load`) or as
    /// [`AcpForkHost::set_model`] set it.
    model: Option<String>,
}

/// `models.currentModelId` of a `session/new` or `session/load` response, for
/// an agent that reports its models (ACP's unstable session model selection).
fn current_model(response: &Value) -> Option<String> {
    response
        .pointer("/models/currentModelId")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// `params` with each key of `meta` set in its `_meta` object, which is
/// created when absent; the request's own `_meta` keys are kept.
fn merge_session_meta(meta: Option<&serde_json::Map<String, Value>>, mut params: Value) -> Value {
    if let Some(meta) = meta {
        let entry = params
            .as_object_mut()
            .map(|object| object.entry("_meta").or_insert_with(|| json!({})));
        if let Some(Value::Object(target)) = entry {
            for (key, value) in meta {
                target.insert(key.clone(), value.clone());
            }
        }
    }
    params
}

/// A multi-session ACP client hosting a parent session and its forks.
pub struct AcpForkHost {
    peer: JsonRpcPeer,
    capabilities: AcpAgentCapabilities,
    agent_name: Option<String>,
    agent_version: Option<String>,
    request_timeout: Duration,
    /// See [`late_update_quiet_window`]; a field so a test can lengthen it.
    late_update_quiet: Option<Duration>,
    turns: Arc<std::sync::Mutex<HashMap<String, SessionTurns>>>,
    /// Merged into the `_meta` of every `session/new` and `session/fork`
    /// ([`Self::with_session_meta`]).
    session_meta: Option<serde_json::Map<String, Value>>,
}

impl std::fmt::Debug for AcpForkHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpForkHost")
            .field("agent_name", &self.agent_name)
            .field("capabilities", &self.capabilities)
            .finish_non_exhaustive()
    }
}

impl AcpForkHost {
    /// Launch the agent and complete the ACP `initialize` handshake, reading
    /// the agent's capabilities from the response.
    pub async fn start(config: AcpHostConfig) -> Result<Self> {
        let mut command = Command::new(&config.program);
        command.args(&config.args);
        for key in &config.env_remove {
            command.env_remove(key);
        }
        command.envs(config.env.iter().cloned());
        crate::agent_fork::set_working_dir(&mut command, &config.working_dir);
        let peer = JsonRpcPeer::spawn(
            command,
            Dialect::JsonRpc2,
            config.stderr_log.clone(),
            Arc::new(answer_agent_request),
        )?;
        let response = peer
            .request(
                "initialize",
                // The host serves neither `fs` nor `terminal`, so it declares
                // no client capabilities at all.
                json!({"protocolVersion": 1, "clientCapabilities": {}}),
                config.request_timeout,
            )
            .await
            .context("ACP initialize")?;
        let capabilities = response
            .get("agentCapabilities")
            .map(AcpAgentCapabilities::from_agent_capabilities)
            .unwrap_or_default();
        let agent_name =
            response.pointer("/agentInfo/name").and_then(Value::as_str).map(str::to_string);
        let agent_version = response
            .pointer("/agentInfo/version")
            .and_then(Value::as_str)
            .map(str::to_string);
        let late_update_quiet =
            late_update_quiet_window(agent_name.as_deref(), agent_version.as_deref());
        Ok(Self {
            peer,
            capabilities,
            agent_name,
            agent_version,
            request_timeout: config.request_timeout,
            late_update_quiet,
            turns: Arc::new(std::sync::Mutex::new(HashMap::new())),
            session_meta: None,
        })
    }

    /// This host sending `meta` as the `_meta` of every `session/new` and
    /// `session/fork`, merged with what a fork adds itself. The Manager's
    /// long-lived host sends claude-code-acp
    /// `{"claudeCode":{"options":{"strictMcpConfig":true}}}`, so the
    /// sessions see only the MCP servers it names
    /// (`specs/Manager-Agent.md` § "The long-lived ACP agent host", `FM-AREQ38`).
    pub fn with_session_meta(mut self, meta: serde_json::Map<String, Value>) -> Self {
        self.session_meta = Some(meta);
        self
    }

    /// Whether the agent's output has closed: it exited, and every request
    /// to it fails.
    pub fn output_closed(&self) -> bool {
        self.peer.is_closed()
    }

    /// `params` with this host's session `_meta` merged into its `_meta`.
    fn with_meta(&self, params: Value) -> Value {
        merge_session_meta(self.session_meta.as_ref(), params)
    }

    /// The agent's capabilities from `initialize`.
    pub fn capabilities(&self) -> &AcpAgentCapabilities {
        &self.capabilities
    }

    /// `agentInfo.name` from `initialize`, when the agent sent one.
    pub fn agent_name(&self) -> Option<&str> {
        self.agent_name.as_deref()
    }

    /// `agentInfo.version` from `initialize`, when the agent sent one (the
    /// version of an adapter such as codex-acp, which has no `--version`).
    pub fn agent_version(&self) -> Option<&str> {
        self.agent_version.as_deref()
    }

    /// The agent process ID, while it runs.
    pub async fn pid(&self) -> Option<u32> {
        self.peer.pid().await
    }

    /// Open a new session in `cwd`.
    pub async fn new_session(&self, cwd: &Path) -> Result<String> {
        let result = self
            .peer
            .request(
                "session/new",
                self.with_meta(json!({"cwd": cwd.display().to_string(), "mcpServers": []})),
                self.request_timeout,
            )
            .await
            .context("ACP session/new")?;
        let session_id = result
            .get("sessionId")
            .and_then(Value::as_str)
            .context("session/new returned no sessionId")?
            .to_string();
        let model = current_model(&result);
        self.turns_mut(|turns| {
            turns.entry(session_id.clone()).or_default().model = model;
        });
        Ok(session_id)
    }

    /// Open an existing session with ACP `session/load`, for an agent that
    /// advertises `loadSession`. The agent replays the session's history as
    /// updates, which no turn of this host collects: a later [`Self::prompt`]
    /// keeps only its own turn's updates.
    pub async fn load_session(&self, session_id: &str, cwd: &Path) -> Result<()> {
        let result = self
            .peer
            .request(
                "session/load",
                json!({
                    "sessionId": session_id,
                    "cwd": cwd.display().to_string(),
                    "mcpServers": [],
                }),
                self.request_timeout,
            )
            .await
            .with_context(|| format!("ACP session/load of {session_id}"))?;
        let model = current_model(&result);
        self.turns_mut(|turns| {
            turns.entry(session_id.to_string()).or_default().model = model;
        });
        Ok(())
    }

    /// The model `session_id` runs on, when the agent reported it on
    /// `session/new` or `session/load`, or [`Self::set_model`] set it.
    pub fn session_model(&self, session_id: &str) -> Option<String> {
        self.turns_mut(|turns| turns.get(session_id).and_then(|turns| turns.model.clone()))
    }

    /// Switch `session_id` to `model` with ACP `session/set_model`
    /// (<https://agentclientprotocol.com/protocol/session-setup>, unstable
    /// session model selection).
    pub async fn set_model(&self, session_id: &str, model: &str) -> Result<()> {
        self.peer
            .request(
                "session/set_model",
                json!({"sessionId": session_id, "modelId": model}),
                self.request_timeout,
            )
            .await
            .with_context(|| format!("ACP session/set_model of {session_id} to {model}"))?;
        self.turns_mut(|turns| {
            turns.entry(session_id.to_string()).or_default().model = Some(model.to_string());
        });
        Ok(())
    }

    /// Run one prompt turn on `session_id` and return the agent's reply text.
    ///
    /// Safe to call concurrently for different sessions of this host: each
    /// call waits for its own response and keeps only its own session's
    /// updates.
    pub async fn prompt(&self, session_id: &str, text: &str) -> Result<TurnOutcome> {
        let mut updates = self.peer.subscribe();
        let started_at = SystemTime::now();
        self.turns_mut(|turns| {
            turns.entry(session_id.to_string()).or_default().in_flight_since = Some(started_at);
        });
        let result = self
            .peer
            .request(
                "session/prompt",
                json!({"sessionId": session_id, "prompt": [{"type": "text", "text": text}]}),
                self.request_timeout,
            )
            .await;
        let finished_at = SystemTime::now();
        self.turns_mut(|turns| {
            let entry = turns.entry(session_id.to_string()).or_default();
            entry.in_flight_since = None;
            if result.is_ok() {
                entry.last_completed_at = Some(finished_at);
            }
        });
        let result = result.with_context(|| format!("ACP session/prompt on {session_id}"))?;
        // Every update the agent sent before its response is already queued:
        // the peer reads stdout in order and broadcasts notifications before
        // it completes the response that follows them.
        let mut turn = drain_matching(&mut updates, |message| {
            session_update_of(message, session_id).cloned()
        })?;
        if let Some(quiet) = self.late_update_quiet {
            let cap = Instant::now() + self.request_timeout;
            turn.extend(collect_late_updates(&mut updates, session_id, quiet, cap).await?);
        }
        Ok(TurnOutcome {
            text: turn.iter().filter_map(agent_message_chunk_text).collect(),
            stop_reason: result.get("stopReason").and_then(Value::as_str).map(str::to_string),
            turn_id: None,
            started_at,
            finished_at,
            updates: turn,
        })
    }

    /// Whether the agent serves `session/fork`, reading the capability first
    /// and probing only when it is not advertised.
    pub async fn fork_support(&self) -> Result<AcpForkSupport> {
        if self.capabilities.session.fork {
            return Ok(AcpForkSupport::Advertised);
        }
        probe_acp_session_fork(&self.peer, self.request_timeout).await
    }

    /// Fork `parent_session_id` at its latest completed turn into a new
    /// session in `cwd`, and return the fork's session ID.
    ///
    /// When the parent has a turn in flight, the in-flight turn is excluded.
    /// Only goose can express that today (`_meta.conversationBefore`, a
    /// timestamp in seconds before which messages are kept); for other agents
    /// a busy parent is [`ForkPointError::ParentBusyUnsupported`].
    pub async fn fork_session(&self, parent_session_id: &str, cwd: &Path) -> Result<String> {
        let turns = self
            .turns_mut(|turns| turns.get(parent_session_id).cloned())
            .unwrap_or_default();
        let mut params = json!({
            "sessionId": parent_session_id,
            "cwd": cwd.display().to_string(),
            "mcpServers": [],
        });
        if let Some(in_flight_since) = turns.in_flight_since {
            if self.agent_name.as_deref() != Some("goose") {
                return Err(ForkPointError::ParentBusyUnsupported {
                    mechanism: "acp_session_fork",
                }
                .into());
            }
            let before = unix_seconds(in_flight_since);
            // goose stamps messages in whole seconds and keeps those created
            // strictly before `conversationBefore`. If the last completed
            // answer and the in-flight prompt share a second, no value keeps
            // the one and drops the other.
            if turns.last_completed_at.map(unix_seconds).is_some_and(|done| done >= before) {
                return Err(ForkPointError::Ambiguous {
                    reason: "the parent's last answer and its in-flight prompt are in the same \
                             second, and goose's fork point has one-second resolution",
                }
                .into());
            }
            params["_meta"] = json!({"conversationBefore": before});
        }
        let result = self
            .peer
            .request("session/fork", self.with_meta(params), self.request_timeout)
            .await
            .context("ACP session/fork")?;
        let fork_id = result
            .get("sessionId")
            .and_then(Value::as_str)
            .context("session/fork returned no sessionId")?
            .to_string();
        self.turns_mut(|turns| {
            turns.entry(fork_id.clone()).or_default();
        });
        Ok(fork_id)
    }

    /// Release a fork session: `session/close` when the agent advertises it.
    /// Returns whether the agent closed it.
    pub async fn close_session(&self, session_id: &str) -> Result<bool> {
        if !self.capabilities.session.close {
            self.turns_mut(|turns| {
                turns.remove(session_id);
            });
            return Ok(false);
        }
        self.peer
            .request(
                "session/close",
                json!({"sessionId": session_id}),
                self.request_timeout,
            )
            .await
            .with_context(|| format!("ACP session/close on {session_id}"))?;
        self.turns_mut(|turns| {
            turns.remove(session_id);
        });
        Ok(true)
    }

    /// Close stdin and wait for the agent to exit.
    pub async fn shutdown(&self, grace: Duration) -> Result<Option<std::process::ExitStatus>> {
        self.peer.shutdown(grace).await
    }

    fn turns_mut<T>(&self, f: impl FnOnce(&mut HashMap<String, SessionTurns>) -> T) -> T {
        let mut guard = self.turns.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard)
    }
}

/// Probe whether an ACP agent routes `session/fork`, without creating a
/// session: fork [`FORK_PROBE_SESSION_ID`], which does not exist.
pub async fn probe_acp_session_fork(
    peer: &JsonRpcPeer,
    timeout: Duration,
) -> Result<AcpForkSupport> {
    match peer
        .request(
            "session/fork",
            json!({"sessionId": FORK_PROBE_SESSION_ID, "cwd": "/", "mcpServers": []}),
            timeout,
        )
        .await
    {
        Err(PeerError::Rpc(RpcError { code, .. })) if code == METHOD_NOT_FOUND => {
            Ok(AcpForkSupport::Unsupported)
        }
        // Any other refusal means the method exists and rejected the bogus ID.
        Err(PeerError::Rpc(_)) => Ok(AcpForkSupport::ServedUnadvertised),
        Ok(result) => bail!(
            "the agent forked a session that does not exist ({result}); refusing to treat its \
             session/fork as trustworthy"
        ),
        Err(other) => Err(other).context("probe session/fork"),
    }
}

/// The text of an `agent_message_chunk` update.
fn agent_message_chunk_text(update: &Value) -> Option<&str> {
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("agent_message_chunk") {
        return None;
    }
    update.pointer("/content/text").and_then(Value::as_str)
}

/// The `update` of `message` when it is a `session/update` of `session_id`.
fn session_update_of<'a>(message: &'a Value, session_id: &str) -> Option<&'a Value> {
    if message.get("method").and_then(Value::as_str) != Some("session/update") {
        return None;
    }
    let params = message.get("params")?;
    if params.get("sessionId").and_then(Value::as_str) != Some(session_id) {
        return None;
    }
    params.get("update")
}

/// The updates of `session_id` that arrive after its `session/prompt`
/// response, from an agent that relays updates out of band (see the module
/// documentation): every update of the session until the session has sent
/// nothing for `quiet`, or until `cap`.
///
/// Any update of the session restarts the quiet window, since the agent's
/// relay forwards a turn's updates of every kind in one ordered stream; other
/// sessions' updates do not, because they say nothing about this session's
/// backlog.
async fn collect_late_updates(
    updates: &mut broadcast::Receiver<Value>,
    session_id: &str,
    quiet: Duration,
    cap: Instant,
) -> Result<Vec<Value>> {
    let mut late = Vec::new();
    let mut silent_until = (Instant::now() + quiet).min(cap);
    loop {
        let message = match tokio::time::timeout_at(silent_until, updates.recv()).await {
            Err(_elapsed) => return Ok(late),
            Ok(Ok(message)) => message,
            // The agent exited: nothing more can arrive.
            Ok(Err(RecvError::Closed)) => return Ok(late),
            Ok(Err(RecvError::Lagged(skipped))) => {
                bail!("lost {skipped} agent notifications while collecting a reply")
            }
        };
        let Some(update) = session_update_of(&message, session_id) else {
            continue;
        };
        silent_until = (Instant::now() + quiet).min(cap);
        late.push(update.clone());
    }
}

/// The host's answer to requests the agent sends it.
fn answer_agent_request(method: &str, _params: &Value) -> Result<Value, RpcError> {
    match method {
        // A fork answers; it is not authorised to act. Cancelling is the ACP
        // outcome that refuses without inventing a user decision.
        "session/request_permission" => Ok(json!({"outcome": {"outcome": "cancelled"}})),
        other => Err(RpcError {
            code: METHOD_NOT_FOUND,
            message: format!("{other} is not served by the fork host"),
            data: None,
        }),
    }
}

fn unix_seconds(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    //! The reply-collection rule of [`AcpForkHost::prompt`].
    //!
    //! Why a scripted agent instead of opencode: the defect these tests guard
    //! is a race inside opencode (see the module documentation) that a real
    //! opencode loses only some of the time, so it cannot show deterministically
    //! that the host survives it. The scripted agent is a real child process on
    //! real stdio, driven through the production [`JsonRpcPeer`]; it only fixes
    //! the wire order to the one opencode produces when it loses the race: part
    //! of the reply, then the `session/prompt` response, then, later, the rest.
    //! `e2e_agent_fork_acp_capability_probe` covers opencode itself.

    use super::*;

    /// A bash ACP agent reporting `agentInfo` `$AGENT_NAME` / `$AGENT_VERSION`,
    /// whose every prompt turn answers `PARENT-` before its response and
    /// `ANSWER-3` after it, preceded by an update of another session.
    ///
    /// With `$TAIL` `delayed` the tail follows the response by 200 ms, which an
    /// agent the host waits for must be given. With `$TAIL` `on-next-request`
    /// it is held until the client's next request, so it reaches the client
    /// strictly after `prompt` has returned: a test of the exact rule then
    /// depends on no timing at all.
    ///
    /// A bash script: it, and the helpers below that drive it, serve only the
    /// `cfg(unix)` tests.
    #[cfg(unix)]
    const SCRIPTED_AGENT: &str = r#"
tail_pending=0
chunk() {
  printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"%s"}}}}\n' "$1" "$2"
}
send_tail() {
  chunk other 'NOT-THIS-SESSION'
  chunk parent 'ANSWER-3'
}
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  if [ "$tail_pending" = 1 ]; then
    send_tail
    tail_pending=0
  fi
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentCapabilities":{},"agentInfo":{"name":"%s","version":"%s"}}}\n' "$id" "$AGENT_NAME" "$AGENT_VERSION" ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"parent"}}\n' "$id" ;;
    *'"method":"session/prompt"'*)
      chunk parent 'PARENT-'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id"
      if [ "$TAIL" = delayed ]; then
        sleep 0.2
        send_tail
      else
        tail_pending=1
      fi ;;
  esac
done
"#;

    /// How [`SCRIPTED_AGENT`] sends the tail of its reply.
    #[cfg(unix)]
    #[derive(Clone, Copy)]
    enum Tail {
        Delayed,
        OnNextRequest,
    }

    #[cfg(unix)]
    async fn scripted_host(
        agent_name: &str,
        agent_version: &str,
        tail: Tail,
    ) -> Result<(AcpForkHost, tempfile::TempDir)> {
        let dir = tempfile::tempdir()?;
        let script = dir.path().join("agent.sh");
        std::fs::write(&script, SCRIPTED_AGENT)?;
        let tail = match tail {
            Tail::Delayed => "delayed",
            Tail::OnNextRequest => "on-next-request",
        };
        let host = AcpForkHost::start(AcpHostConfig {
            program: PathBuf::from("bash"),
            args: vec![script.display().to_string()],
            env: vec![
                ("AGENT_NAME".to_string(), agent_name.to_string()),
                ("AGENT_VERSION".to_string(), agent_version.to_string()),
                ("TAIL".to_string(), tail.to_string()),
            ],
            env_remove: Vec::new(),
            working_dir: dir.path().to_path_buf(),
            stderr_log: Some(dir.path().join("stderr.log")),
            request_timeout: Duration::from_secs(30),
        })
        .await?;
        Ok((host, dir))
    }

    /// Shut the host down and check that [`SCRIPTED_AGENT`] left on its own:
    /// its read loop ends at stdin EOF, so it exits 0 long before the grace,
    /// and is never the one killed when the grace runs out.
    #[cfg(unix)]
    async fn shut_down_cleanly(host: &AcpForkHost) -> Result<()> {
        let status = host.shutdown(Duration::from_secs(30)).await?;
        let status = status.context("the scripted agent had already been reaped")?;
        assert!(
            status.success(),
            "the scripted agent did not exit cleanly: {status:?}"
        );
        Ok(())
    }

    /// Regression: opencode's reply used to be cut at the `session/prompt`
    /// response (`PARENT-` instead of `PARENT-ANSWER-3` in
    /// `e2e_agent_fork_acp_capability_probe`).
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn opencode_reply_text_streamed_after_the_prompt_response_is_kept() -> Result<()> {
        // 1.14.31 is the version the dev shell pins.
        let (mut host, _dir) = scripted_host("OpenCode", "1.14.31", Tail::Delayed).await?;
        assert_eq!(host.late_update_quiet, Some(OUT_OF_BAND_SETTLE_QUIET));
        // Far longer than the scripted 200 ms gap, so a slow host cannot make
        // the test pass or fail by timing; the production window is asserted
        // above.
        host.late_update_quiet = Some(Duration::from_secs(3));
        let session = host.new_session(Path::new("/")).await?;
        let outcome = host.prompt(&session, "PARENT-TURN-3").await?;
        assert_eq!(outcome.text, "PARENT-ANSWER-3");
        assert_eq!(outcome.stop_reason.as_deref(), Some("end_turn"));
        // The turn's updates are its own session's, the late tail included,
        // and not the other session's chunk sent between them.
        let texts: Vec<&str> = outcome
            .updates
            .iter()
            .filter_map(|update| update.pointer("/content/text")?.as_str())
            .collect();
        assert_eq!(texts, ["PARENT-", "ANSWER-3"]);
        shut_down_cleanly(&host).await?;
        Ok(())
    }

    /// An agent that conforms to ACP, and an opencode release with the
    /// ordering fixed, get the exact rule: the reply is what preceded the
    /// response, and the host does not wait after it. The tail is held until
    /// after `prompt` returns, so the text cannot depend on how fast the host
    /// drains its queue.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_conforming_agents_reply_ends_at_the_prompt_response() -> Result<()> {
        for (name, version) in [("goose", "1.9.0"), ("OpenCode", "1.18.14")] {
            let (host, _dir) = scripted_host(name, version, Tail::OnNextRequest).await?;
            assert_eq!(host.late_update_quiet, None, "{name} {version}");
            let session = host.new_session(Path::new("/")).await?;
            let outcome = host.prompt(&session, "PARENT-TURN-3").await?;
            assert_eq!(outcome.text, "PARENT-", "{name} {version}");
            assert_eq!(outcome.updates.len(), 1, "{name} {version}");
            shut_down_cleanly(&host).await?;
        }
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_opencode_releases_before_the_ordering_fix_are_waited_for() {
        let waited = Some(OUT_OF_BAND_SETTLE_QUIET);
        for (name, version, expected) in [
            // The pinned version, and the last release before the fix.
            (Some("OpenCode"), Some("1.14.31"), waited),
            (Some("OpenCode"), Some("1.18.13"), waited),
            (Some("OpenCode"), Some("v1.17.9"), waited),
            // Versions that cannot be placed relative to the fix.
            (Some("OpenCode"), Some("local"), waited),
            (Some("OpenCode"), Some("1.18.14-beta.1"), waited),
            (Some("OpenCode"), Some("1.18"), waited),
            (Some("OpenCode"), Some("1.+18.14"), waited),
            (Some("OpenCode"), None, waited),
            // The fix and later.
            (Some("OpenCode"), Some("1.18.14"), None),
            (Some("OpenCode"), Some("1.19.0"), None),
            (Some("OpenCode"), Some("2.0.0"), None),
            // Other agents, whatever their version.
            (Some("opencode"), Some("1.14.31"), None),
            (Some("goose"), Some("1.14.31"), None),
            (Some("claude-code-acp"), None, None),
            (Some("codex-acp"), None, None),
            (None, Some("1.14.31"), None),
        ] {
            assert_eq!(
                late_update_quiet_window(name, version),
                expected,
                "{name:?} {version:?}"
            );
        }
    }

    /// The host's session `_meta` is added to a request's `_meta`, keeping
    /// what the request set itself (a goose fork point), and a request
    /// without one gets one.
    #[test]
    fn session_meta_is_merged_into_a_requests_meta() {
        let meta = serde_json::json!({"claudeCode": {"options": {"strictMcpConfig": true}}});
        let meta = meta.as_object().expect("an object");
        let plain = merge_session_meta(Some(meta), json!({"cwd": "/w", "mcpServers": []}));
        assert_eq!(
            plain["_meta"]["claudeCode"]["options"]["strictMcpConfig"],
            json!(true)
        );
        assert_eq!(plain["mcpServers"], json!([]));
        let fork = merge_session_meta(
            Some(meta),
            json!({"sessionId": "s", "_meta": {"conversationBefore": 7}}),
        );
        assert_eq!(fork["_meta"]["conversationBefore"], json!(7));
        assert_eq!(
            fork["_meta"]["claudeCode"]["options"]["strictMcpConfig"],
            json!(true)
        );
        let untouched = json!({"cwd": "/w"});
        assert_eq!(merge_session_meta(None, untouched.clone()), untouched);
    }
}
