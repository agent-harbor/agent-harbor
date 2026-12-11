// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A client of the Codex app-server (`codex app-server`) that hosts a parent
//! thread and forks it **inside the same process** with `thread/fork`.
//!
//! Protocol reference: the v2 app-server protocol in
//! `third-party/codex/codex-rs/app-server-protocol/src/protocol/v2/` (and the
//! JSON schema `codex app-server generate-json-schema --experimental` emits
//! for the installed version). The methods used:
//!
//! - `initialize` (`clientInfo`, `capabilities.experimentalApi`) followed by
//!   the `initialized` notification;
//! - `thread/start`, `turn/start`, and the `item/completed` (an
//!   `agentMessage` item carries the reply) and `turn/completed`
//!   notifications;
//! - `thread/fork` with `ephemeral: true`: only an ephemeral fork of a root
//!   thread may reuse the parent's `prompt_cache_key` (Codex `bc5957eac9`,
//!   2026-09-11, first released in 0.155). An ephemeral fork of a paginated
//!   thread must also pass `excludeTurns: true`. `lastTurnId` forks through a
//!   completed turn, which is how a busy parent is forked at its latest
//!   completed turn;
//! - `thread/unsubscribe` releases the fork; the server unloads a thread with
//!   no subscribers after `thread_unload_delay_secs`, which
//!   [`CodexAppServerHost::release_thread`] waits for through
//!   `thread/loaded/list`;
//! - `thread/compact/start` (`threadId` only) compacts a thread
//!   ([`CodexAppServerHost::compact_thread`], EP16); the compaction runs as a
//!   turn holding one `contextCompaction` item.
//!
//! `thread/fork`'s cache-preserving `experimentalPredictionMode` needs a
//! loaded, persisted parent and no configuration overrides. Codex 0.154.0, the
//! version the dev shell pins, does not have the field; the host sends it only
//! when asked ([`ThreadForkOptions::prediction_mode`]).
//!
//! Every approval the server asks for is declined: a fork answers a question
//! and is not authorised to act.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::broadcast::error::RecvError;

use super::jsonrpc::{Dialect, JsonRpcPeer, METHOD_NOT_FOUND, RpcError};
use super::{ForkPointError, TurnOutcome};

/// How to launch the app-server.
#[derive(Debug, Clone)]
pub struct CodexAppServerConfig {
    /// The `codex` binary.
    pub program: PathBuf,
    /// Arguments placed before `app-server`'s own: normally empty.
    pub leading_args: Vec<String>,
    /// `-c key=value` overrides and other `app-server` arguments.
    pub app_server_args: Vec<String>,
    /// Environment variables to set.
    pub env: Vec<(String, String)>,
    /// Environment variables to remove.
    pub env_remove: Vec<String>,
    /// The process working directory (the parent's working directory).
    pub working_dir: PathBuf,
    /// Where the server's stderr is appended.
    pub stderr_log: Option<PathBuf>,
    /// Deadline for one request, and for one turn to complete.
    pub request_timeout: Duration,
}

/// Options for [`CodexAppServerHost::fork_thread`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadForkOptions {
    /// Fork ephemerally (in memory only). Required for the parent's cache key
    /// from Codex 0.155; on 0.154.0 every fork sends its own.
    pub ephemeral: bool,
    /// Ask for `experimentalPredictionMode`. Rejected by versions without it.
    pub prediction_mode: bool,
}

impl Default for ThreadForkOptions {
    fn default() -> Self {
        Self {
            ephemeral: true,
            prediction_mode: false,
        }
    }
}

/// How a release ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadRelease {
    /// The server confirmed the unsubscribe.
    pub unsubscribed: bool,
    /// The thread left `thread/loaded/list` before the deadline.
    pub unloaded: bool,
}

/// A completed [`CodexAppServerHost::compact_thread`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadCompaction {
    /// The `contextCompaction` item's ID.
    pub item_id: String,
    /// When the item started.
    pub started_at: SystemTime,
    /// When it completed.
    pub ended_at: SystemTime,
    /// The compaction turn's final status.
    pub turn_status: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct ThreadTurns {
    in_flight: bool,
    last_completed_turn_id: Option<String>,
}

/// A Codex app-server process hosting a parent thread and its forks.
pub struct CodexAppServerHost {
    peer: JsonRpcPeer,
    request_timeout: Duration,
    turns: Arc<std::sync::Mutex<HashMap<String, ThreadTurns>>>,
}

impl std::fmt::Debug for CodexAppServerHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexAppServerHost").finish_non_exhaustive()
    }
}

impl CodexAppServerHost {
    /// Launch `codex app-server` and complete its `initialize` handshake.
    pub async fn start(config: CodexAppServerConfig) -> Result<Self> {
        let mut command = Command::new(&config.program);
        command
            .args(&config.leading_args)
            .arg("app-server")
            .args(&config.app_server_args);
        for key in &config.env_remove {
            command.env_remove(key);
        }
        command.envs(config.env.iter().cloned());
        crate::agent_fork::set_working_dir(&mut command, &config.working_dir);
        let peer = JsonRpcPeer::spawn(
            command,
            Dialect::Bare,
            config.stderr_log.clone(),
            Arc::new(decline_server_request),
        )?;
        peer.request(
            "initialize",
            json!({
                "clientInfo": {"name": "agent-harbor", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"experimentalApi": true},
            }),
            config.request_timeout,
        )
        .await
        .context("Codex app-server initialize")?;
        peer.notify("initialized", json!({}), config.request_timeout)
            .await
            .context("Codex app-server initialized")?;
        Ok(Self {
            peer,
            request_timeout: config.request_timeout,
            turns: Arc::new(std::sync::Mutex::new(HashMap::new())),
        })
    }

    /// The server process ID, while it runs.
    pub async fn pid(&self) -> Option<u32> {
        self.peer.pid().await
    }

    /// Start a persisted thread in `cwd` and return its ID.
    pub async fn start_thread(&self, cwd: &Path) -> Result<String> {
        let result = self
            .peer
            .request(
                "thread/start",
                json!({"cwd": cwd.display().to_string()}),
                self.request_timeout,
            )
            .await
            .context("Codex thread/start")?;
        let thread_id = thread_id_of(&result).context("thread/start returned no thread id")?;
        self.turns_mut(|turns| {
            turns.entry(thread_id.clone()).or_default();
        });
        Ok(thread_id)
    }

    /// Run one turn on `thread_id` and return its reply.
    ///
    /// Safe to call concurrently for different threads of this server.
    pub async fn turn(&self, thread_id: &str, text: &str) -> Result<TurnOutcome> {
        let mut notifications = self.peer.subscribe();
        let started_at = SystemTime::now();
        self.turns_mut(|turns| turns.entry(thread_id.to_string()).or_default().in_flight = true);
        let outcome = async {
            let started = self
                .peer
                .request(
                    "turn/start",
                    json!({"threadId": thread_id, "input": [{"type": "text", "text": text}]}),
                    self.request_timeout,
                )
                .await
                .with_context(|| format!("Codex turn/start on {thread_id}"))?;
            let turn_id = started
                .pointer("/turn/id")
                .and_then(Value::as_str)
                .context("turn/start returned no turn id")?
                .to_string();
            let deadline = Instant::now() + self.request_timeout;
            let mut replies = Vec::new();
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let message = match tokio::time::timeout(remaining, notifications.recv()).await {
                    Err(_) => bail!("turn {turn_id} on {thread_id} did not complete in time"),
                    Ok(Err(RecvError::Lagged(skipped))) => {
                        bail!("lost {skipped} notifications while waiting for turn {turn_id}")
                    }
                    Ok(Err(RecvError::Closed)) => bail!("the app-server exited mid-turn"),
                    Ok(Ok(message)) => message,
                };
                let params = message.get("params").unwrap_or(&Value::Null);
                if params.get("threadId").and_then(Value::as_str) != Some(thread_id) {
                    continue;
                }
                match message.get("method").and_then(Value::as_str) {
                    Some("item/completed")
                        if params.pointer("/item/type").and_then(Value::as_str)
                            == Some("agentMessage") =>
                    {
                        if let Some(text) = params.pointer("/item/text").and_then(Value::as_str) {
                            replies.push(text.to_string());
                        }
                    }
                    Some("turn/completed") => {
                        let status = params
                            .pointer("/turn/status")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        return Ok((turn_id, replies, status));
                    }
                    _ => {}
                }
            }
        }
        .await;
        let finished_at = SystemTime::now();
        self.turns_mut(|turns| {
            let entry = turns.entry(thread_id.to_string()).or_default();
            entry.in_flight = false;
            if let Ok((turn_id, _, _)) = &outcome {
                entry.last_completed_turn_id = Some(turn_id.clone());
            }
        });
        let (turn_id, replies, status) = outcome?;
        Ok(TurnOutcome {
            text: replies.join("\n"),
            stop_reason: status,
            turn_id: Some(turn_id),
            started_at,
            finished_at,
            updates: Vec::new(),
        })
    }

    /// Fork `parent_thread_id` at its latest completed turn and return the
    /// fork's thread ID. A turn in flight on the parent is excluded with
    /// `lastTurnId`.
    pub async fn fork_thread(
        &self,
        parent_thread_id: &str,
        options: ThreadForkOptions,
    ) -> Result<String> {
        let turns =
            self.turns_mut(|turns| turns.get(parent_thread_id).cloned()).unwrap_or_default();
        let mut params = json!({"threadId": parent_thread_id, "ephemeral": options.ephemeral});
        if options.ephemeral {
            // Required for an ephemeral fork of a paginated thread; the fork's
            // history is the parent's, so nothing is lost by not echoing it.
            params["excludeTurns"] = json!(true);
        }
        if options.prediction_mode {
            params["experimentalPredictionMode"] = json!(true);
        }
        if turns.in_flight {
            let Some(last) = turns.last_completed_turn_id else {
                return Err(ForkPointError::NoCompletedTurn.into());
            };
            params["lastTurnId"] = json!(last);
        }
        let result = self
            .peer
            .request("thread/fork", params, self.request_timeout)
            .await
            .context("Codex thread/fork")?;
        let fork_id = thread_id_of(&result).context("thread/fork returned no thread id")?;
        self.turns_mut(|turns| {
            turns.entry(fork_id.clone()).or_default();
        });
        Ok(fork_id)
    }

    /// Compact `thread_id` (EP16): `thread/compact/start`, then wait for the
    /// `contextCompaction` item it runs as to complete and its turn to end.
    ///
    /// Codex runs a requested compaction as a turn of its own holding one
    /// `contextCompaction` item (`item/started`, `item/completed`); the
    /// deprecated `thread/compacted` notification is not used. Whether the
    /// compaction ran locally (reading `compact_prompt`) or at the provider is
    /// Codex's choice by provider ([`crate::agent_compaction::CompactionProvider`]).
    pub async fn compact_thread(&self, thread_id: &str) -> Result<ThreadCompaction> {
        let mut notifications = self.peer.subscribe();
        self.turns_mut(|turns| turns.entry(thread_id.to_string()).or_default().in_flight = true);
        let outcome = async {
            self.peer
                .request(
                    "thread/compact/start",
                    json!({"threadId": thread_id}),
                    self.request_timeout,
                )
                .await
                .with_context(|| format!("Codex thread/compact/start on {thread_id}"))?;
            let deadline = Instant::now() + self.request_timeout;
            let mut item: Option<(String, SystemTime)> = None;
            let mut ended_at = None;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let message = match tokio::time::timeout(remaining, notifications.recv()).await {
                    Err(_) => bail!("the compaction of {thread_id} did not complete in time"),
                    Ok(Err(RecvError::Lagged(skipped))) => {
                        bail!("lost {skipped} notifications while compacting {thread_id}")
                    }
                    Ok(Err(RecvError::Closed)) => bail!("the app-server exited mid-compaction"),
                    Ok(Ok(message)) => message,
                };
                let params = message.get("params").unwrap_or(&Value::Null);
                if params.get("threadId").and_then(Value::as_str) != Some(thread_id) {
                    continue;
                }
                let is_compaction = params.pointer("/item/type").and_then(Value::as_str)
                    == Some("contextCompaction");
                match message.get("method").and_then(Value::as_str) {
                    Some("item/started") if is_compaction => {
                        let id = params
                            .pointer("/item/id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        item = Some((id, SystemTime::now()));
                    }
                    Some("item/completed") if is_compaction => ended_at = Some(SystemTime::now()),
                    Some("turn/completed") => {
                        let status = params
                            .pointer("/turn/status")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let (Some((item_id, started_at)), Some(ended_at)) = (item, ended_at) else {
                            bail!(
                                "the compaction turn on {thread_id} ended ({status:?}) without a \
                                 completed contextCompaction item"
                            );
                        };
                        return Ok(ThreadCompaction {
                            item_id,
                            started_at,
                            ended_at,
                            turn_status: status,
                        });
                    }
                    _ => {}
                }
            }
        }
        .await;
        self.turns_mut(|turns| turns.entry(thread_id.to_string()).or_default().in_flight = false);
        outcome
    }

    /// The IDs of the threads the server holds in memory.
    pub async fn loaded_threads(&self) -> Result<Vec<String>> {
        let result = self
            .peer
            .request("thread/loaded/list", json!({}), self.request_timeout)
            .await
            .context("Codex thread/loaded/list")?;
        Ok(result
            .get("data")
            .and_then(Value::as_array)
            .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default())
    }

    /// Release a fork: unsubscribe, then wait up to `unload_deadline` for the
    /// server to unload it.
    pub async fn release_thread(
        &self,
        thread_id: &str,
        unload_deadline: Duration,
    ) -> Result<ThreadRelease> {
        let result = self
            .peer
            .request(
                "thread/unsubscribe",
                json!({"threadId": thread_id}),
                self.request_timeout,
            )
            .await
            .with_context(|| format!("Codex thread/unsubscribe on {thread_id}"))?;
        let unsubscribed = result.get("status").and_then(Value::as_str) == Some("unsubscribed");
        self.turns_mut(|turns| {
            turns.remove(thread_id);
        });
        let deadline = Instant::now() + unload_deadline;
        loop {
            if !self.loaded_threads().await?.iter().any(|id| id == thread_id) {
                return Ok(ThreadRelease {
                    unsubscribed,
                    unloaded: true,
                });
            }
            if Instant::now() >= deadline {
                return Ok(ThreadRelease {
                    unsubscribed,
                    unloaded: false,
                });
            }
            // Polling an in-process list; the server unloads on its own timer.
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Close stdin and wait for the server to exit.
    pub async fn shutdown(&self, grace: Duration) -> Result<Option<std::process::ExitStatus>> {
        self.peer.shutdown(grace).await
    }

    fn turns_mut<T>(&self, f: impl FnOnce(&mut HashMap<String, ThreadTurns>) -> T) -> T {
        let mut guard = self.turns.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard)
    }
}

fn thread_id_of(result: &Value) -> Option<String> {
    result.pointer("/thread/id").and_then(Value::as_str).map(str::to_string)
}

/// Decline every approval the app-server asks for; refuse anything else.
fn decline_server_request(method: &str, _params: &Value) -> Result<Value, RpcError> {
    if method.ends_with("requestApproval") || method.ends_with("Approval") {
        return Ok(json!({"decision": "decline"}));
    }
    Err(RpcError {
        code: METHOD_NOT_FOUND,
        message: format!("{method} is not served by the fork host"),
        data: None,
    })
}
