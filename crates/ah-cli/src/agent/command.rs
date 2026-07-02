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
