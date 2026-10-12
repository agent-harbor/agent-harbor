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

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};
use tokio::process::Command;

use super::jsonrpc::{Dialect, JsonRpcPeer, METHOD_NOT_FOUND, PeerError, RpcError};
use super::{ForkPointError, TurnOutcome, drain_matching};
use crate::agent_init::AcpAgentCapabilities;

/// The session ID the fork probe asks to fork. It names no session, so an
/// agent that serves `session/fork` refuses it without creating anything.
pub const FORK_PROBE_SESSION_ID: &str = "ah-fork-capability-probe-nonexistent-session";

/// How to launch the agent an [`AcpForkHost`] drives.
#[derive(Debug, Clone)]
pub struct AcpHostConfig {
    /// The agent binary.
    pub program: PathBuf,
    /// Its arguments (`["acp"]` for goose).
    pub args: Vec<String>,
    /// Environment variables to set.
    pub env: Vec<(String, String)>,
    /// Environment variables to remove from the inherited environment.
    pub env_remove: Vec<String>,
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
}

/// A multi-session ACP client hosting a parent session and its forks.
pub struct AcpForkHost {
    peer: JsonRpcPeer,
    capabilities: AcpAgentCapabilities,
    agent_name: Option<String>,
    agent_version: Option<String>,
    request_timeout: Duration,
    turns: Arc<std::sync::Mutex<HashMap<String, SessionTurns>>>,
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
        Ok(Self {
            peer,
            capabilities,
            agent_name,
            agent_version,
            request_timeout: config.request_timeout,
            turns: Arc::new(std::sync::Mutex::new(HashMap::new())),
        })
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
                json!({"cwd": cwd.display().to_string(), "mcpServers": []}),
                self.request_timeout,
            )
            .await
            .context("ACP session/new")?;
        let session_id = result
            .get("sessionId")
            .and_then(Value::as_str)
            .context("session/new returned no sessionId")?
            .to_string();
        self.turns_mut(|turns| {
            turns.entry(session_id.clone()).or_default();
        });
        Ok(session_id)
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
        let chunks = drain_matching(&mut updates, |message| {
            if message.get("method").and_then(Value::as_str) != Some("session/update") {
                return None;
            }
            let params = message.get("params")?;
            if params.get("sessionId").and_then(Value::as_str) != Some(session_id) {
                return None;
            }
            let update = params.get("update")?;
            if update.get("sessionUpdate").and_then(Value::as_str) != Some("agent_message_chunk") {
                return None;
            }
            update.pointer("/content/text").and_then(Value::as_str).map(str::to_string)
        })?;
        Ok(TurnOutcome {
            text: chunks.concat(),
            stop_reason: result.get("stopReason").and_then(Value::as_str).map(str::to_string),
            turn_id: None,
            started_at,
            finished_at,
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
            .request("session/fork", params, self.request_timeout)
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
