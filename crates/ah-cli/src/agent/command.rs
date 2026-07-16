// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `ah agent command` namespace: agent-invoked, in-session commands.
//!
//! `ah agent command <subcommand>` groups commands that an **agent invokes
//! during its own session** — as opposed to operator/launcher commands such as
//! `ah agent start`. Every command in this namespace assumes an active session
//! context and resolves the current session id and executor from the
//! environment the agent runs in (the same env the recording infrastructure
//! uses: `AH_SESSION_ID`, the remote-server URL, and the recordings dir).
//!
//! It is modeled on the existing `ah agent followers` in-session subgroup and
//! is the home for agent-driven session-control verbs.
//!
//! # Available Subcommands
//!
//! - `switch-os` — migrate the current session's leader execution to an
//!   executor of a target OS (see [`SwitchOsArgs`]).
//!
//! See the design spec for the full flow:
//! `specs/Public/Session-Leadership-Migration.md`, and the CLI surface in
//! `specs/Public/CLI.md`.
//!
//! ## Milestone scope (Session-Leadership-Migration M0)
//!
//! M0 delivers the CLI surface plus the **synchronous AHR
//! flush-and-block-until-acked** primitive. `switch-os` therefore:
//!   1. resolves the active session/executor context,
//!   2. force-drains the event spool to the server and blocks until the
//!      server's `acknowledged_seq` covers the full recorded history, then
//!      finalizes the recording,
//!   3. returns at the documented **M1 handoff seam** — the server-side switch
//!      request, target provisioning, working-tree materialization, and session
//!      continuation are implemented in M1/M2/M3.

use std::time::Duration;

use ah_domain_types::OperatingSystem;
use ah_rest_api_contract::cross_agent_messaging::{CrossAgentRequest, parse_recipient};
use anyhow::{Context, Result};
use async_trait::async_trait;
use clap::{Args, Subcommand};
use tracing::{info, warn};

/// Default upper bound for the synchronous AHR flush before `switch-os` gives
/// up and reports failure (the session stays local; the agent continues).
const DEFAULT_FLUSH_DEADLINE: Duration = Duration::from_secs(120);

/// Environment variable carrying the active session id (set by the recording
/// infrastructure for every in-session `ah` invocation).
const ENV_SESSION_ID: &str = "AH_SESSION_ID";
/// Environment variable carrying this executor's identifier, when known.
const ENV_EXECUTOR_ID: &str = "AH_EXECUTOR_ID";
/// Environment variable carrying the upstream `ah serve` URL that the session's
/// recording is streamed to.
const ENV_REMOTE_SERVER: &str = "AH_REMOTE_SERVER";

/// The `ah agent command` subcommand group.
#[derive(Subcommand, Clone, Debug)]
pub enum CommandCommands {
    /// Migrate the current session's leader execution to a target-OS executor.
    ///
    /// Flushes the recorded history to the server (blocking until fully
    /// acknowledged), then requests a leadership handoff. The local agent
    /// exits once the server confirms; the server launches a fresh agent to
    /// continue the session on the target executor.
    ///
    /// Examples:
    ///   ah agent command switch-os linux
    ///   ah agent command switch-os windows --executor win-builder-3
    #[command(name = "switch-os")]
    SwitchOs(SwitchOsArgs),

    /// Message an agent — or, subject to policy, a person — that owns a resource
    /// this session lacks (another OS, specific hardware, a live deployment, a
    /// subsystem, or a decision), addressed by capability / responsibility /
    /// role / id.
    ///
    /// The recipient is resolved through the recipient directory; policy is
    /// enforced (org-context request category, budget/loop caps, the approval
    /// gate for human / production recipients); the message is dispatched on the
    /// resolved path (agent `Session::deliver`, or human Notification Routing).
    /// `--await` parks for a reply; `--advisory` forces the recipient-side
    /// approval gate.
    ///
    /// Examples:
    ///   ah agent command message os=windows --message "run the tests" --await
    ///   ah agent command message staging-deploy --message "roll back to v1.4"
    ///   ah agent command message role:product-owner --message "allow empty carts?" --category product.decision
    #[command(name = "message")]
    Message(MessageArgs),
}

/// Arguments for `ah agent command message`.
#[derive(Args, Clone, Debug)]
pub struct MessageArgs {
    /// The recipient descriptor: `os=windows` / `hardware=fpga` (capability),
    /// `staging-deploy` (responsibility), `role:product-owner` (org role), or
    /// `id:<session_id|ah_user_id>`.
    #[arg(value_name = "RECIPIENT")]
    pub recipient: String,

    /// The message body.
    #[arg(long = "message", value_name = "TEXT")]
    pub message: String,

    /// Park this session on the outstanding request and wait for the reply
    /// (Session-Lifecycle Dormant-awaiting-input, resolved by the correlated
    /// reply or the autonomy-curve timeout fallback).
    #[arg(long = "await", default_value_t = false)]
    pub await_reply: bool,

    /// The org-context request category the send is scoped to (e.g.
    /// `product.decision`, `publication.approve`). Under-granted categories are
    /// recorded and routed to an approver / the Manager rather than sent.
    #[arg(long = "category", value_name = "CAT")]
    pub category: Option<String>,

    /// Force the recipient-side approval (advisory) gate: the message is a
    /// proposal until the responsible human (or an autonomy policy) approves it.
    #[arg(long = "advisory", default_value_t = false)]
    pub advisory: bool,
}

/// Arguments for `ah agent command switch-os`.
#[derive(Args, Clone, Debug)]
pub struct SwitchOsArgs {
    /// Target operating system for the session's new leader executor.
    #[arg(value_name = "OS", value_enum)]
    pub os: OperatingSystem,

    /// Pin the migration to a specific target executor machine instead of
    /// letting the server provision/select one.
    #[arg(long = "executor", value_name = "EXECUTOR_ID")]
    pub executor: Option<String>,
}

/// The active in-session context an agent-invoked command resolves from its
/// environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionContext {
    /// The active session id (`AH_SESSION_ID`).
    pub session_id: String,
    /// This executor's identifier, when the launcher exported it.
    pub executor_id: Option<String>,
    /// The upstream `ah serve` URL the recording is streamed to, when the
    /// session is running against a remote server.
    pub remote_server: Option<String>,
}

impl SessionContext {
    /// Resolve the active session context from the process environment.
    ///
    /// This mirrors how the other in-session `ah agent` commands discover the
    /// session: the recording infrastructure exports `AH_SESSION_ID` (and,
    /// where applicable, the executor id and the remote-server URL) into every
    /// process launched inside the session.
    pub fn from_env() -> Result<Self> {
        let session_id = std::env::var(ENV_SESSION_ID)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .with_context(|| {
                format!(
                    "no active session: {ENV_SESSION_ID} is not set. \
                     `ah agent command` subcommands must be invoked by an agent inside its session."
                )
            })?;
        let executor_id =
            std::env::var(ENV_EXECUTOR_ID).ok().filter(|value| !value.trim().is_empty());
        let remote_server =
            std::env::var(ENV_REMOTE_SERVER).ok().filter(|value| !value.trim().is_empty());
        Ok(Self {
            session_id,
            executor_id,
            remote_server,
        })
    }
}

/// The synchronous AHR flush trigger: force-drain the session's event spool to
/// the server and block until the server's `acknowledged_seq` covers the full
/// recorded history, then finalize the recording.
///
/// Abstracted behind a trait so the CLI dispatch test can drive `switch-os`
/// against an in-memory double while production wires it to the real
/// [`ah_daemon::uploader::AhrUploader`]-backed flush against the resolved
/// remote server (see [`UploaderFlusher`]).
#[async_trait]
pub trait AhrFlusher: Send + Sync {
    /// Flush and block until the server has acknowledged the full recorded
    /// history for `session_id`. Returns the acknowledged high-water-mark.
    async fn flush_and_block_until_acked(&self, session_id: &str) -> Result<u64>;
}

/// Production flusher: builds an [`AhrUploader`] pointed at the resolved
/// remote server, adopts the session's on-disk spool state, then performs the
/// synchronous flush-and-block-until-acked.
///
/// [`AhrUploader`]: ah_daemon::uploader::AhrUploader
pub struct UploaderFlusher {
    remote_server: String,
    recordings_dir: std::path::PathBuf,
    deadline: Duration,
}

impl UploaderFlusher {
    /// Construct a flusher for the given remote server and recordings dir.
    pub fn new(remote_server: String, recordings_dir: std::path::PathBuf) -> Self {
        Self {
            remote_server,
            recordings_dir,
            deadline: DEFAULT_FLUSH_DEADLINE,
        }
    }
}

#[async_trait]
impl AhrFlusher for UploaderFlusher {
    async fn flush_and_block_until_acked(&self, session_id: &str) -> Result<u64> {
        let uploader =
            ah_daemon::uploader::AhrUploader::new(&self.remote_server, self.recordings_dir.clone())
                .with_context(|| {
                    format!(
                        "failed to construct AHR uploader for remote server {}",
                        self.remote_server
                    )
                })?;
        // Adopt the on-disk `.uploaded` marker so the uploader resumes from the
        // last acknowledged offset rather than re-uploading the whole history.
        ah_daemon::uploader::ensure_session_loaded(&uploader, session_id).await;
        let acked = uploader.flush_and_block_until_acked(session_id, None, self.deadline).await?;
        // The full history is now durable on the server: finalize the upstream
        // recording at the flushed high-water-mark.
        uploader.finalize(session_id, acked).await?;
        Ok(acked)
    }
}

/// Outcome of a `switch-os` invocation.
///
/// In M0 the command completes the synchronous flush and stops at the handoff
/// seam; this struct records what was accomplished and the target the handoff
/// (M1) will use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchOsOutcome {
    /// The resolved session id.
    pub session_id: String,
    /// The source executor id, when known.
    pub source_executor: Option<String>,
    /// The target OS requested.
    pub target_os: OperatingSystem,
    /// The pinned target executor, when `--executor` was supplied.
    pub target_executor: Option<String>,
    /// The acknowledged sequence high-water-mark after the synchronous flush.
    pub flushed_seq: u64,
}

impl SwitchOsArgs {
    /// Execute `ah agent command switch-os`.
    ///
    /// Resolves the active session context from the environment, then performs
    /// the M0 synchronous AHR flush via the production [`UploaderFlusher`].
    pub async fn run(&self) -> Result<()> {
        let ctx = SessionContext::from_env()?;
        let recordings_dir = resolve_recordings_dir(&ctx.session_id);
        let remote_server = ctx.remote_server.clone().with_context(|| {
            format!(
                "session {} has no upstream server ({ENV_REMOTE_SERVER} unset); \
                 switch-os requires a server to hold the flushed history before a handoff",
                ctx.session_id
            )
        })?;
        let flusher = UploaderFlusher::new(remote_server, recordings_dir);
        let outcome = self.run_with_flusher(&ctx, &flusher).await?;
        // CLI primary output: allowed to use println for user-facing output.
        #[allow(clippy::disallowed_methods)]
        {
            println!(
                "switch-os: flushed session {} history to seq {} (target OS {:?}{})",
                outcome.session_id,
                outcome.flushed_seq,
                outcome.target_os,
                outcome
                    .target_executor
                    .as_deref()
                    .map(|e| format!(", pinned executor {e}"))
                    .unwrap_or_default(),
            );
        }
        Ok(())
    }

    /// Core logic, parameterized over the [`AhrFlusher`] so tests can inject a
    /// network double.
    ///
    /// M0 performs the synchronous flush and returns at the handoff seam.
    /// The server-side switch request, target provisioning, working-tree
    /// materialization, and session continuation are M1/M2/M3 and are NOT
    /// performed here.
    pub async fn run_with_flusher(
        &self,
        ctx: &SessionContext,
        flusher: &dyn AhrFlusher,
    ) -> Result<SwitchOsOutcome> {
        info!(
            component = "ah-cli",
            session_id = %ctx.session_id,
            target_os = ?self.os,
            target_executor = ?self.executor,
            "switch-os: flushing recorded history before requesting handoff"
        );

        // Step 1 (Session-Leadership-Migration flow): flush AHR to the server
        // and BLOCK until the server acknowledges the full recorded history.
        // switch-os must not proceed on a partial flush.
        let flushed_seq =
            flusher.flush_and_block_until_acked(&ctx.session_id).await.with_context(|| {
                format!(
                    "switch-os: failed to flush session {} history to the server; \
                     the session stays on the current executor",
                    ctx.session_id
                )
            })?;

        info!(
            component = "ah-cli",
            session_id = %ctx.session_id,
            flushed_seq,
            "switch-os: server acknowledged the full recorded history"
        );

        // ---- M1 handoff seam ------------------------------------------------
        // At this point the server holds the complete history (and, in M2, the
        // fenced content-addressed snapshot). The server-side handoff
        // orchestration itself now lives in M1 —
        // `ah_rest_server::switch_os::SwitchOsOrchestrator::handle_switch_os`:
        //   * request the switch server-side (validate entitlement/policy,
        //     accept, confirm the flushed history is held) — M1 (done)
        //   * on confirmation, exit the local agent; session → Dormant — M1 (done)
        //   * provision/select the target executor + retire the source — M1 (done)
        //   * emit the session-leadership-migration handoff event — M1 (done)
        //   * materialize the VCS working tree (content-addressed import) — M2
        //   * continue the session on the target executor — M2
        //   * presence-skip placement optimization — M3
        // This CLI surface stops here with the history safely flushed and the
        // handoff target recorded in [`SwitchOsOutcome`]; the client-side call
        // that hands `SwitchOsOutcome` to the server orchestrator (and the M2
        // working-tree materialization + continuation) is the remaining seam.
        warn!(
            component = "ah-cli",
            session_id = %ctx.session_id,
            "switch-os: history flushed; the server-side handoff orchestration is available (M1) \
             but the M2 working-tree materialization + continuation is not yet wired. \
             The session remains on the current executor until that lands."
        );

        Ok(SwitchOsOutcome {
            session_id: ctx.session_id.clone(),
            source_executor: ctx.executor_id.clone(),
            target_os: self.os,
            target_executor: self.executor.clone(),
            flushed_seq,
        })
    }
}

/// The outcome of dispatching a cross-agent message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageOutcome {
    /// The correlation id tying a reply back to this request.
    pub correlation_id: String,
    /// The recipients the directory resolved the descriptor to (their ids /
    /// display names), for user-facing confirmation.
    pub resolved: Vec<String>,
    /// The reply body, when `--await` was set and a reply arrived in time.
    pub reply: Option<String>,
    /// A human-readable note about the policy decision / dispatch status.
    pub note: String,
}

/// The seam the CLI dispatches a resolved cross-agent request through.
///
/// Abstracted behind a trait so the dispatch unit test can drive `message`
/// against an in-memory double while production wires it to the server-side
/// cross-agent endpoint (see [`HttpMessageDispatcher`]). The server owns the
/// recipient directory (task DAG, executor capability advertisement, org roles),
/// the policy enforcement, and the actual `Session::deliver_as` /
/// Notification-Routing dispatch — the CLI is the thin in-session front-end.
#[async_trait]
pub trait MessageDispatcher: Send + Sync {
    /// Dispatch the request; return the resolved recipients + (awaited) reply.
    async fn dispatch(
        &self,
        ctx: &SessionContext,
        request: &CrossAgentRequest,
    ) -> Result<MessageOutcome>;
}

/// Production dispatcher: POSTs the cross-agent request to the server's
/// per-session cross-agent messaging endpoint, which owns directory resolution,
/// policy enforcement, and dispatch.
///
/// ## M3 server-wiring seam
///
/// The client here is complete: it resolves the active session, parses the
/// recipient, builds the correlated [`CrossAgentRequest`], and POSTs it. The
/// **server handler** for `POST /api/v1/sessions/{id}/messages` — which drives
/// the [`ah_rest_api_contract::cross_agent_messaging`] `Directory` /
/// `evaluate_message_policy` and the `Session::deliver_as` / Notification-Routing
/// dispatch — is the remaining M3 seam (the directory needs live DB access the
/// pure resolver deliberately does not embed). This mirrors how `switch-os`
/// stops at a documented handoff seam.
pub struct HttpMessageDispatcher {
    remote_server: String,
}

impl HttpMessageDispatcher {
    /// Construct a dispatcher pointed at the session's upstream server.
    pub fn new(remote_server: String) -> Self {
        Self { remote_server }
    }
}

#[async_trait]
impl MessageDispatcher for HttpMessageDispatcher {
    async fn dispatch(
        &self,
        ctx: &SessionContext,
        request: &CrossAgentRequest,
    ) -> Result<MessageOutcome> {
        let url = format!(
            "{}/api/v1/sessions/{}/messages",
            self.remote_server.trim_end_matches('/'),
            ctx.session_id
        );
        let client = reqwest::Client::new();
        let resp = client
            .post(&url)
            .json(request)
            .send()
            .await
            .with_context(|| format!("failed to POST cross-agent message to {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!(
                "cross-agent message endpoint returned {status}: {body} \
                 (the server-side cross-agent handler is the outstanding M3 seam)"
            );
        }
        // The server echoes the resolved recipients + optional awaited reply.
        let value: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
        let resolved = value
            .get("resolved")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let reply = value.get("reply").and_then(|v| v.as_str()).map(String::from);
        Ok(MessageOutcome {
            correlation_id: request.correlation_id.clone(),
            resolved,
            reply,
            note: "dispatched to server".to_string(),
        })
    }
}

impl MessageArgs {
    /// Execute `ah agent command message`.
    pub async fn run(&self) -> Result<()> {
        let ctx = SessionContext::from_env()?;
        let remote_server = ctx.remote_server.clone().with_context(|| {
            format!(
                "session {} has no upstream server ({ENV_REMOTE_SERVER} unset); \
                 `message` requires a server to resolve the recipient directory and dispatch",
                ctx.session_id
            )
        })?;
        let dispatcher = HttpMessageDispatcher::new(remote_server);
        let outcome = self.run_with_dispatcher(&ctx, &dispatcher).await?;
        #[allow(clippy::disallowed_methods)]
        {
            println!(
                "message: {} (correlation {})",
                outcome.note, outcome.correlation_id
            );
            if !outcome.resolved.is_empty() {
                println!("  resolved recipients: {}", outcome.resolved.join(", "));
            }
            if let Some(reply) = &outcome.reply {
                println!("  reply: {reply}");
            }
        }
        Ok(())
    }

    /// Core logic, parameterized over the [`MessageDispatcher`] so tests can
    /// inject an in-memory double.
    ///
    /// Parses the recipient descriptor, builds the correlated request from the
    /// flags, and dispatches. Recipient resolution, policy enforcement, and the
    /// actual delivery all happen on the resolved path the dispatcher fronts.
    pub async fn run_with_dispatcher(
        &self,
        ctx: &SessionContext,
        dispatcher: &dyn MessageDispatcher,
    ) -> Result<MessageOutcome> {
        let descriptor = parse_recipient(&self.recipient)
            .with_context(|| format!("invalid recipient {:?}", self.recipient))?;
        let mut request =
            CrossAgentRequest::new(ctx.session_id.clone(), descriptor, self.message.clone());
        request.await_reply = self.await_reply;
        request.category = self.category.clone();
        request.advisory = self.advisory;

        info!(
            component = "ah-cli",
            session_id = %ctx.session_id,
            recipient = %self.recipient,
            await_reply = self.await_reply,
            advisory = self.advisory,
            category = ?self.category,
            correlation_id = %request.correlation_id,
            "message: dispatching cross-agent request"
        );

        dispatcher.dispatch(ctx, &request).await
    }
}

/// Resolve the recordings directory for the session, honoring the same
/// isolation knobs as the recording store: `AH_RECORDINGS_DIR`, then
/// `AH_HOME/recordings`, then the platform default.
fn resolve_recordings_dir(_session_id: &str) -> std::path::PathBuf {
    std::env::var_os("AH_RECORDINGS_DIR")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("AH_HOME")
                .filter(|value| !value.is_empty())
                .map(|value| std::path::PathBuf::from(value).join("recordings"))
        })
        .unwrap_or_else(|| {
            dirs::data_dir()
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .join("agent-harbor")
                .join("recordings")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// In-memory flush double that records the session it was asked to flush
    /// and returns a scripted acked high-water-mark.
    struct RecordingFlusher {
        acked: u64,
        seen: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl AhrFlusher for RecordingFlusher {
        async fn flush_and_block_until_acked(&self, session_id: &str) -> Result<u64> {
            self.seen.lock().unwrap().push(session_id.to_string());
            Ok(self.acked)
        }
    }

    #[test]
    fn switch_os_parses_os_and_executor() {
        use clap::Parser;
        #[derive(Parser, Debug)]
        struct TestCli {
            #[command(flatten)]
            args: SwitchOsArgs,
        }
        let cli = TestCli::parse_from(["test", "windows", "--executor", "win-builder-3"]);
        assert_eq!(cli.args.os, OperatingSystem::Windows);
        assert_eq!(cli.args.executor.as_deref(), Some("win-builder-3"));

        let cli = TestCli::parse_from(["test", "linux"]);
        assert_eq!(cli.args.os, OperatingSystem::Linux);
        assert!(cli.args.executor.is_none());
    }

    /// In-memory dispatcher double that records the requests it is handed and
    /// returns a scripted reply.
    struct RecordingDispatcher {
        seen: Mutex<Vec<CrossAgentRequest>>,
        reply: Option<String>,
    }

    #[async_trait]
    impl MessageDispatcher for RecordingDispatcher {
        async fn dispatch(
            &self,
            _ctx: &SessionContext,
            request: &CrossAgentRequest,
        ) -> Result<MessageOutcome> {
            self.seen.lock().unwrap().push(request.clone());
            Ok(MessageOutcome {
                correlation_id: request.correlation_id.clone(),
                resolved: vec!["windows-builder".to_string()],
                reply: self.reply.clone(),
                note: "dispatched (double)".to_string(),
            })
        }
    }

    #[test]
    fn message_parses_recipient_and_flags() {
        use clap::Parser;
        #[derive(Parser, Debug)]
        struct TestCli {
            #[command(flatten)]
            args: MessageArgs,
        }
        let cli = TestCli::parse_from([
            "test",
            "os=windows",
            "--message",
            "run the tests",
            "--await",
            "--category",
            "product.decision",
            "--advisory",
        ]);
        assert_eq!(cli.args.recipient, "os=windows");
        assert_eq!(cli.args.message, "run the tests");
        assert!(cli.args.await_reply);
        assert!(cli.args.advisory);
        assert_eq!(cli.args.category.as_deref(), Some("product.decision"));
    }

    #[tokio::test]
    async fn message_builds_correlated_request_from_flags() {
        let ctx = SessionContext {
            session_id: "impl-session".to_string(),
            executor_id: None,
            remote_server: Some("http://server.example".to_string()),
        };
        let args = MessageArgs {
            recipient: "os=windows".to_string(),
            message: "run the Windows test suite".to_string(),
            await_reply: true,
            category: Some("build.run".to_string()),
            advisory: false,
        };
        let dispatcher = RecordingDispatcher {
            seen: Mutex::new(Vec::new()),
            reply: Some("all tests passed".to_string()),
        };
        let outcome = args.run_with_dispatcher(&ctx, &dispatcher).await.unwrap();

        let seen = dispatcher.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let req = &seen[0];
        assert_eq!(req.from_session, "impl-session");
        assert!(req.await_reply);
        assert_eq!(req.category.as_deref(), Some("build.run"));
        assert!(!req.advisory);
        assert!(req.correlation_id.starts_with("xam-"));
        assert!(matches!(
            req.recipient,
            ah_rest_api_contract::cross_agent_messaging::RecipientDescriptor::ByCapability { .. }
        ));
        // The awaited reply is surfaced back to the caller.
        assert_eq!(outcome.reply.as_deref(), Some("all tests passed"));
        assert_eq!(outcome.correlation_id, req.correlation_id);
    }

    #[tokio::test]
    async fn switch_os_flushes_resolved_session_before_handoff_seam() {
        let ctx = SessionContext {
            session_id: "sess-42".to_string(),
            executor_id: Some("linux-exec-1".to_string()),
            remote_server: Some("http://server.example".to_string()),
        };
        let args = SwitchOsArgs {
            os: OperatingSystem::Macos,
            executor: None,
        };
        let flusher = RecordingFlusher {
            acked: 17,
            seen: Mutex::new(Vec::new()),
        };
        let outcome = args.run_with_flusher(&ctx, &flusher).await.unwrap();
        // The synchronous flush ran against the resolved active session.
        assert_eq!(flusher.seen.lock().unwrap().as_slice(), &["sess-42"]);
        assert_eq!(outcome.session_id, "sess-42");
        assert_eq!(outcome.source_executor.as_deref(), Some("linux-exec-1"));
        assert_eq!(outcome.target_os, OperatingSystem::Macos);
        assert_eq!(outcome.flushed_seq, 17);
    }
}
