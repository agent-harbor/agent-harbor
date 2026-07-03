// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `RunningAgent` adapter on top of a PTY-recorded agent process.
//!
//! This is the SC32 PTY backend. It wraps a `tokio::process::Child` whose
//! stdin/stdout flow through a passthrough recorder, plus an optional
//! per-agent session-file watcher that translates the agent's native
//! JSONL session log into canonical `SessionEvent`s.
//!
//! ## Design notes
//!
//! The full ah-recorder `PassthroughRecorder` has a large surface area
//! (terminal emulation, session sockets, follower fan-out, .ahr writers).
//! `PtyRunningAgent` exposes only what the trait needs:
//!
//! - **Input delivery**: bytes are written directly to a writer the
//!   caller supplies at construction. For real agents this is the PTY
//!   master writer; for tests it can be any `AsyncWrite` (e.g. a pipe).
//! - **Event observation**: the caller may attach a
//!   [`SessionFileWatcher`] whose events are translated through
//!   `SessionFileEvent::entry_type.to_observed_event_kind()` and bridged
//!   into [`SessionEvent`]s.
//! - **Exit handling**: a `tokio::sync::Notify` plus an `i32` exit code
//!   are populated by the lifecycle task the caller spawns through
//!   [`PtyRunningAgent::notify_exited`].
//!
//! Future work tracked in `specs/Public/RunningAgent.md`:
//! - Promote the `is_at_prompt` predicate into the `AgentOutputMatcher`
//!   trait and consult it before writing `Prompt` payloads, so we can
//!   refuse to inject when the agent is mid-tool-execution.
//! - Wire `set_model` and `respond_to_permission` to keystroke macros
//!   driven by the matcher (currently NotSupported with a TODO).

use std::collections::VecDeque;
use std::sync::Arc;

use ah_core::observed_events::ObservedEventKind;
use ah_core::task_manager::SessionEvent;
use ah_domain_types::{LogLevel, ToolStatus};
use ah_running_agent::{
    AgentCapabilities, AgentInput, CommandRedirect, RunningAgent, RunningAgentError,
    RunningAgentResult,
};
use async_trait::async_trait;
use chrono::Utc;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{Mutex as TokioMutex, Notify, broadcast, mpsc};
use tokio::task::JoinHandle;
use tracing::debug;

use crate::session_watchers::{SessionFileEvent, SessionFileWatcher};

/// Trait alias for the writer half of a PTY master (or any byte sink the
/// caller wants to drive). Boxed and pinned so we can hold a `dyn`
/// implementation without burdening the call site with generics.
pub type PtyWriter = Box<dyn AsyncWrite + Send + Unpin>;

/// Adapter that exposes a PTY-recorded agent process as a [`RunningAgent`].
///
/// Construct via [`PtyRunningAgent::new`]; bytes-to-PTY input goes through
/// the caller-supplied writer; events to subscribers come from the
/// optional session-file watcher attached via [`PtyRunningAgent::attach_watcher`].
pub struct PtyRunningAgent {
    session_id: String,
    /// Writer that delivers bytes to the agent (PTY master writer in
    /// production; an arbitrary pipe in tests).
    writer: Arc<TokioMutex<PtyWriter>>,
    /// Channel out to subscribers.
    events_tx: broadcast::Sender<SessionEvent>,
    /// Rolling buffer of the most-recent N bytes of agent output, used
    /// for a future `is_at_prompt` predicate. Wrapped so callers can
    /// inspect it.
    output_buffer: Arc<TokioMutex<VecDeque<u8>>>,
    /// Holds the watcher's background forwarder so it lives as long as
    /// the adapter does.
    watcher_task: TokioMutex<Option<JoinHandle<()>>>,
    /// Flips to `true` once the underlying agent exits.
    exited: Arc<TokioMutex<bool>>,
    /// Signals `wait_for_exit` watchers.
    exit_signal: Arc<Notify>,
    /// Populated by [`PtyRunningAgent::notify_exited`].
    exit_code: Arc<TokioMutex<i32>>,
}

/// Maximum bytes retained in [`PtyRunningAgent::output_buffer`].
pub const OUTPUT_BUFFER_BYTES: usize = 64 * 1024;

impl PtyRunningAgent {
    /// Construct a PTY adapter around a writer that delivers bytes to the
    /// agent.
    ///
    /// The caller is responsible for spawning the agent process, hooking
    /// up the PTY, and calling [`Self::feed_output`] (or attaching a
    /// recorder that does so) to keep `output_buffer` warm.
    pub fn new(session_id: impl Into<String>, writer: PtyWriter) -> Self {
        let (events_tx, _) = broadcast::channel(256);
        Self {
            session_id: session_id.into(),
            writer: Arc::new(TokioMutex::new(writer)),
            events_tx,
            output_buffer: Arc::new(TokioMutex::new(VecDeque::with_capacity(
                OUTPUT_BUFFER_BYTES,
            ))),
            watcher_task: TokioMutex::new(None),
            exited: Arc::new(TokioMutex::new(false)),
            exit_signal: Arc::new(Notify::new()),
            exit_code: Arc::new(TokioMutex::new(0)),
        }
    }

    /// Push bytes the agent has produced into the rolling output buffer
    /// and emit a corresponding [`SessionEvent::Log`] (level Debug). Real
    /// callers wire this up to the PTY reader; tests can call it
    /// directly.
    pub async fn feed_output(&self, bytes: &[u8]) {
        let mut buf = self.output_buffer.lock().await;
        for &b in bytes {
            if buf.len() == OUTPUT_BUFFER_BYTES {
                buf.pop_front();
            }
            buf.push_back(b);
        }
    }

    /// Snapshot of the current rolling output buffer. Useful for tests
    /// and for the forthcoming `is_at_prompt` predicate.
    pub async fn current_buffer(&self) -> Vec<u8> {
        self.output_buffer.lock().await.iter().copied().collect()
    }

    /// Attach a session-file watcher and start forwarding its events.
    ///
    /// The watcher must already be in a state where calling `start` on it
    /// produces a receiver — this adapter takes ownership of the watcher
    /// and drives it to completion in a background task.
    pub async fn attach_watcher(
        &self,
        mut watcher: Box<dyn SessionFileWatcher>,
        start_from_end: bool,
    ) -> Result<(), crate::session_watchers::SessionWatcherError> {
        let rx = watcher.start(start_from_end).await?;
        let events_tx = self.events_tx.clone();
        let session_id = self.session_id.clone();
        let task = tokio::spawn(async move {
            forward_watcher_events(session_id, rx, events_tx).await;
            drop(watcher);
        });
        let mut guard = self.watcher_task.lock().await;
        if let Some(prev) = guard.replace(task) {
            prev.abort();
        }
        Ok(())
    }

    /// Manually emit a SessionEvent to all subscribers. Used by tests and
    /// by callers that want to signal `UserInput`/`Status` transitions
    /// from outside the watcher pipeline.
    pub fn emit(&self, event: SessionEvent) {
        let _ = self.events_tx.send(event);
    }

    /// Mark the underlying agent as exited with the supplied code.
    /// Wakes all `wait_for_exit` watchers.
    pub async fn notify_exited(&self, code: i32) {
        *self.exit_code.lock().await = code;
        *self.exited.lock().await = true;
        self.exit_signal.notify_waiters();
    }
}

/// Background task body that pumps `SessionFileEvent`s through the
/// observed-events bridge into broadcast `SessionEvent`s.
async fn forward_watcher_events(
    session_id: String,
    mut rx: mpsc::Receiver<SessionFileEvent>,
    events_tx: broadcast::Sender<SessionEvent>,
) {
    while let Some(file_event) = rx.recv().await {
        let observed = match file_event.entry_type.to_observed_event_kind() {
            Some(k) => k,
            None => continue,
        };
        let ts = file_event.detected_at;
        let session_evt = observed_event_to_session_event(observed, &session_id, ts);
        if let Some(evt) = session_evt {
            if events_tx.send(evt).is_err() {
                debug!(
                    session_id = %session_id,
                    "PtyRunningAgent watcher forwarder: no subscribers, dropping event"
                );
            }
        }
    }
    debug!(session_id = %session_id, "PtyRunningAgent watcher channel closed");
}

/// Translate an [`ObservedEventKind`] into a canonical [`SessionEvent`].
///
/// This is a deliberately narrow bridge — only the variants the PTY
/// backend can produce are covered. Anything else falls back to a
/// [`SessionEvent::Log`] so the event surfaces to subscribers.
fn observed_event_to_session_event(
    kind: ObservedEventKind,
    session_id: &str,
    ts: chrono::DateTime<Utc>,
) -> Option<SessionEvent> {
    match kind {
        ObservedEventKind::AgentMessage {
            content,
            is_thinking,
        } => {
            if is_thinking {
                Some(SessionEvent::Thought {
                    thought: content,
                    reasoning: None,
                    ts,
                })
            } else {
                Some(SessionEvent::Log {
                    level: LogLevel::Info,
                    message: content,
                    tool_execution_id: None,
                    ts,
                })
            }
        }
        ObservedEventKind::UserMessage { content } => Some(SessionEvent::UserInput {
            author: "user".to_string(),
            content,
            ts,
        }),
        ObservedEventKind::ToolExecution {
            tool_name,
            args,
            result,
            duration_ms: _,
        } => {
            let tool_execution_id = format!("{session_id}:{}", uuid_short());
            let status = if result.is_error {
                ToolStatus::Failed
            } else {
                ToolStatus::Started
            };
            Some(SessionEvent::ToolUse {
                tool_name,
                tool_args: args,
                tool_execution_id,
                status,
                ts,
            })
        }
        ObservedEventKind::SessionInfo { .. } => None,
        // Other kinds (terminal commands, sub-agent envelopes, raw LLM
        // requests) don't have a clean PTY-layer mapping; surface them
        // as Info logs so downstream consumers still see them.
        other => Some(SessionEvent::Log {
            level: LogLevel::Info,
            message: format!("{other:?}"),
            tool_execution_id: None,
            ts,
        }),
    }
}

fn uuid_short() -> String {
    // Use a simple timestamp-derived nonce; we don't have a `uuid` dep
    // in scope and a strict identifier isn't required at this layer.
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("{nanos:x}")
}

#[async_trait]
impl RunningAgent for PtyRunningAgent {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities::PTY
    }

    async fn send_input(&self, input: AgentInput) -> RunningAgentResult<()> {
        match input {
            AgentInput::Prompt(text) => {
                // TODO(SC32 follow-up): consult an `is_at_prompt` predicate
                // on the per-agent matcher before injecting. Until that
                // predicate exists, we deliver the bytes verbatim and let
                // the agent decide. Most TUI agents accept stray prompt
                // text by treating it as keystrokes; failures here
                // typically surface in the next status event.
                let mut writer = self.writer.lock().await;
                let mut payload = Vec::with_capacity(text.len() + 1);
                payload.extend_from_slice(text.as_bytes());
                payload.push(b'\n');
                writer
                    .write_all(&payload)
                    .await
                    .map_err(|e| RunningAgentError::SendFailed(format!("PTY write: {e}")))?;
                writer
                    .flush()
                    .await
                    .map_err(|e| RunningAgentError::SendFailed(format!("PTY flush: {e}")))?;
                // Surface the input on the event stream so observers see
                // what was injected.
                self.emit(SessionEvent::UserInput {
                    author: "user".to_string(),
                    content: text,
                    ts: Utc::now(),
                });
                Ok(())
            }
            AgentInput::Keystrokes(bytes) => {
                let mut writer = self.writer.lock().await;
                writer
                    .write_all(&bytes)
                    .await
                    .map_err(|e| RunningAgentError::SendFailed(format!("PTY write: {e}")))?;
                writer
                    .flush()
                    .await
                    .map_err(|e| RunningAgentError::SendFailed(format!("PTY flush: {e}")))?;
                Ok(())
            }
            AgentInput::AcpRequest(_) => Err(RunningAgentError::not_supported(
                "PtyRunningAgent has no ACP control channel; use Keystrokes",
            )),
        }
    }

    fn subscribe_events(&self) -> broadcast::Receiver<SessionEvent> {
        self.events_tx.subscribe()
    }

    async fn set_model(&self, _model_id: &str) -> RunningAgentResult<()> {
        // TODO(SC32 follow-up): teach the per-agent matchers to recognise
        // the model-selection sub-UI of each TUI (e.g. claude /model) and
        // synthesise the keystroke sequence to land on the requested id.
        Err(RunningAgentError::not_supported(
            "PtyRunningAgent: set_model requires per-agent keystroke macros (TODO)",
        ))
    }

    async fn respond_to_permission(&self, _req_id: &str, _allow: bool) -> RunningAgentResult<()> {
        // TODO(SC32 follow-up): detect permission prompts via the per-agent
        // matcher and route allow/deny to the right keystroke (y/N, 1/2,
        // etc.). For now PTY agents handle this in the TUI itself.
        Err(RunningAgentError::not_supported(
            "PtyRunningAgent: permission responses require keystroke macros (TODO)",
        ))
    }

    async fn stop(&self) -> RunningAgentResult<()> {
        // The adapter does not own the underlying child process — the
        // caller controls it via the PassthroughRecorder. We surface
        // "stop intent" by sending Ctrl-D + Ctrl-C through the writer
        // and flipping the exit flag.
        let mut writer = self.writer.lock().await;
        // Best-effort interrupt sequence; ignore errors so stop is idempotent.
        let _ = writer.write_all(&[0x04]).await; // Ctrl-D / EOF
        let _ = writer.write_all(&[0x03]).await; // Ctrl-C / SIGINT
        let _ = writer.flush().await;
        drop(writer);

        // Abort any attached watcher task.
        if let Some(handle) = self.watcher_task.lock().await.take() {
            handle.abort();
        }

        *self.exited.lock().await = true;
        self.exit_signal.notify_waiters();
        Ok(())
    }

    async fn wait_for_exit(&self) -> RunningAgentResult<i32> {
        loop {
            if *self.exited.lock().await {
                return Ok(*self.exit_code.lock().await);
            }
            self.exit_signal.notified().await;
        }
    }

    async fn set_command_redirect(&self, _redirect: CommandRedirect) -> RunningAgentResult<()> {
        // `PtyRunningAgent` wraps only a byte writer into an already-spawned
        // agent's PTY — it does NOT own the process spawn, so there is nothing
        // here to redirect the agent's commands/file ops through yet. Honestly
        // returning `NotSupported` (rather than silently storing an ignored
        // value) keeps `command_redirect: false` in `AgentCapabilities::PTY`
        // truthful.
        //
        // FUTURE SEAM (tracked in specs/Public/RunningAgent.md): this is the
        // intended place to honor a redirect for the NATIVE-TUI path. When
        // `PtyRunningAgent` owns the PTY spawn, it will inject the command-trace
        // shim `LD_PRELOAD` plus `_redirect.agent_env()` (the SINGLE shared
        // redirect-env construction — see
        // `ah_running_agent::CommandRedirect::agent_env`) into the child's
        // environment at spawn time, so the native TUI's self-exec'd commands
        // route to the redirect target. Today the live native `ah ssh --agent
        // <native>` path performs that same injection in
        // `crates/ah-cli/src/agent/start.rs` (`build_agent_config` merges the
        // shim; `remote_agent_env` supplies `AH_REMOTE_COMMAND_EXEC_SOCKET`),
        // and its behavior is proven by the always-on integration cell
        // `remote_agent_matrix_native_tui_command_lands_on_real_remote_fs`.
        Err(RunningAgentError::not_supported(
            "PtyRunningAgent: command redirect requires PTY-spawn injection (TODO)",
        ))
    }

    async fn is_running(&self) -> bool {
        !*self.exited.lock().await
    }
}

impl Drop for PtyRunningAgent {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.watcher_task.try_lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::DuplexStream;

    fn make_agent(session_id: &str) -> (PtyRunningAgent, DuplexStream) {
        // 1 KiB duplex pipe is enough for tests; the "writer" end is
        // handed to PtyRunningAgent, the "reader" end stays with the
        // test so it can assert on bytes the agent received.
        let (writer_end, reader_end) = tokio::io::duplex(1024);
        let agent = PtyRunningAgent::new(session_id, Box::new(writer_end));
        (agent, reader_end)
    }

    #[tokio::test]
    async fn prompt_writes_text_and_newline_to_pty() {
        let (agent, mut reader) = make_agent("pty-1");
        let mut rx = agent.subscribe_events();
        agent.send_input(AgentInput::Prompt("hello".to_string())).await.expect("send");

        let mut buf = [0u8; 16];
        let n = tokio::io::AsyncReadExt::read(&mut reader, &mut buf).await.expect("read pty");
        assert_eq!(&buf[..n], b"hello\n");

        let evt = tokio::time::timeout(Duration::from_millis(500), rx.recv())
            .await
            .expect("waited")
            .expect("recv");
        match evt {
            SessionEvent::UserInput { content, .. } => assert_eq!(content, "hello"),
            other => panic!("expected UserInput, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn keystrokes_write_raw_bytes() {
        let (agent, mut reader) = make_agent("pty-2");
        agent
            .send_input(AgentInput::Keystrokes(vec![0x1b, b'[', b'A']))
            .await
            .expect("send");
        let mut buf = [0u8; 8];
        let n = tokio::io::AsyncReadExt::read(&mut reader, &mut buf).await.expect("read");
        assert_eq!(&buf[..n], &[0x1b, b'[', b'A']);
    }

    #[tokio::test]
    async fn acp_request_rejected() {
        let (agent, _reader) = make_agent("pty-3");
        let err = agent
            .send_input(AgentInput::AcpRequest(serde_json::Value::Null))
            .await
            .expect_err("must reject");
        assert!(matches!(err, RunningAgentError::NotSupported(_)));
    }

    #[tokio::test]
    async fn set_model_and_permissions_are_not_supported() {
        let (agent, _reader) = make_agent("pty-4");
        let err = agent.set_model("claude-3.5").await.expect_err("must reject");
        assert!(matches!(err, RunningAgentError::NotSupported(_)));
        let err = agent.respond_to_permission("req-1", true).await.expect_err("must reject");
        assert!(matches!(err, RunningAgentError::NotSupported(_)));
    }

    #[tokio::test]
    async fn output_buffer_is_bounded_and_observable() {
        let (agent, _reader) = make_agent("pty-5");
        agent.feed_output(b"hello").await;
        agent.feed_output(b" world").await;
        let snapshot = agent.current_buffer().await;
        assert_eq!(snapshot.as_slice(), b"hello world");
    }

    #[tokio::test]
    async fn notify_exited_wakes_waiters() {
        let (agent, _reader) = make_agent("pty-6");
        let agent = Arc::new(agent);
        let cloned = Arc::clone(&agent);
        let waiter = tokio::spawn(async move { cloned.wait_for_exit().await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(agent.is_running().await);
        agent.notify_exited(13).await;
        let code = tokio::time::timeout(Duration::from_millis(500), waiter)
            .await
            .expect("timed out")
            .expect("join")
            .expect("ok");
        assert_eq!(code, 13);
        assert!(!agent.is_running().await);
    }
}
