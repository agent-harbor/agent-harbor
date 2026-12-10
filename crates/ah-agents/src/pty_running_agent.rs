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
//! Future work tracked in `specs/RunningAgent.md`:
//! - Promote the `is_at_prompt` predicate into the `AgentOutputMatcher`
//!   trait and consult it before writing `Prompt` payloads, so we can
//!   refuse to inject when the agent is mid-tool-execution.
//! - Wire `set_model` and `respond_to_permission` to keystroke macros
//!   driven by the matcher (currently NotSupported with a TODO).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_core::observed_events::ObservedEventKind;
use ah_core::task_manager::SessionEvent;
use ah_domain_types::{LogLevel, ToolStatus};
use ah_running_agent::{
    AgentCapabilities, AgentInput, CommandRedirect, RunningAgent, RunningAgentError,
    RunningAgentResult, Session, SessionDeliverer,
};
use ah_scenario_format::QuestionSpec;
use ah_scenario_format::agent_question::QuestionAgent;
use ah_scenario_format::agent_question::tui::{QuestionDriver, drive, keystrokes_to_bytes};
use async_trait::async_trait;
use chrono::Utc;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{Mutex as TokioMutex, Notify, broadcast, mpsc};
use tokio::task::JoinHandle;
use tracing::debug;

use crate::native_tui_question::{
    ParkedQuestion, answer_to_question_spec, recognize_from_bytes, recognized_to_contract,
    target_focus_index,
};
use crate::session_watchers::{SessionFileEvent, SessionFileWatcher};

/// Shared [`Session`] handle (matching the [`ah_running_agent::SessionRegistry`]
/// storage shape) the native-TUI question pipe parks/releases through.
type SharedSession = Arc<TokioMutex<Session>>;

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
    /// `true` when this instance OWNS the agent's PTY spawn (constructed via
    /// [`PtyRunningAgent::spawn`]). Only then can `set_command_redirect` inject
    /// the redirect env at spawn time, so only then does this instance advertise
    /// `command_redirect: true`. Instances built with [`PtyRunningAgent::new`]
    /// wrap an already-spawned agent's writer and cannot honor a redirect.
    command_redirect_capable: bool,
    /// The redirect this spawn was launched with (only meaningful when
    /// `command_redirect_capable`). Retained so callers/tests can confirm which
    /// [`CommandRedirect`] was injected at spawn.
    active_redirect: TokioMutex<CommandRedirect>,
    /// Handle to the owned child process, when this instance spawned it. Held so
    /// the lifecycle (kill on `stop`, reap for exit) is owned by the adapter.
    child: TokioMutex<Option<SpawnedChild>>,
    /// The agent identity used to pick the right native-TUI question recognizer
    /// (Agent-Question-Automation M12). When `None`, the question pipe is inert
    /// (no recognizer is run and `respond_to_permission` cannot drive keystrokes).
    /// Threaded in via [`PtyRunningAgent::with_question_agent`].
    question_agent: Option<QuestionAgent>,
    /// The emulated terminal geometry the native-TUI recognizer runs against
    /// (Agent-Question-Automation M13 screen-size-adaptive). Defaults to the
    /// historical 80x24 fallback; set the agent's ACTUAL PTY size via
    /// [`PtyRunningAgent::set_screen_size`] so recognition/confirmation follow the
    /// real geometry instead of a fixed screen.
    screen_size: TokioMutex<crate::native_tui_question::ScreenSize>,
    /// The question the session is currently parked on (recognized from the
    /// native-TUI screen), if any. Set by [`PtyRunningAgent::park_question`] and
    /// cleared once an answer is delivered + confirmed.
    parked_question: TokioMutex<Option<ParkedQuestion>>,
    /// Optional M4 [`Session`] the question pipe parks/releases through
    /// (`await_question` on park, `resume` on a confirmed answer) so a native-TUI
    /// question becomes a first-class blocking-question timeline event identical
    /// to the ACP path. When absent, the pipe still emits the
    /// [`SessionEvent::AgentQuestion`] on the event channel and holds park state.
    session: TokioMutex<Option<SharedSession>>,
    /// Every chunk of the agent's terminal output, as it arrives, for
    /// consumers that must see the stream rather than the rolling
    /// [`Self::current_buffer`] snapshot — the Gemini CLI compaction observer
    /// scans it for the notice that ends a compaction (EP16,
    /// `crate::agent_compaction::ScreenSignalScanner`).
    output_tx: broadcast::Sender<Vec<u8>>,
}

/// Capacity of [`PtyRunningAgent::subscribe_output`]'s channel, in chunks. A
/// subscriber that falls this far behind loses the oldest chunks
/// (`RecvError::Lagged`), never blocks the reader.
const OUTPUT_CHANNEL_CHUNKS: usize = 1024;

/// The child + PTY reader-pump owned by a [`PtyRunningAgent::spawn`] instance.
struct SpawnedChild {
    /// The spawned agent process (std child; the slave is its controlling tty).
    child: std::process::Child,
    /// Background task pumping PTY-master output into `feed_output`.
    reader_task: Option<JoinHandle<()>>,
}

/// Maximum bytes retained in [`PtyRunningAgent::output_buffer`].
pub const OUTPUT_BUFFER_BYTES: usize = 64 * 1024;

/// How long the native-TUI question pipe waits for the agent's redraw to confirm
/// an injected answer landed before reporting it un-confirmed. The real agent
/// repaints its screen asynchronously after receiving the keystrokes.
const CONFIRM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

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
            command_redirect_capable: false,
            active_redirect: TokioMutex::new(CommandRedirect::Local),
            child: TokioMutex::new(None),
            question_agent: None,
            screen_size: TokioMutex::new(crate::native_tui_question::ScreenSize::default()),
            parked_question: TokioMutex::new(None),
            session: TokioMutex::new(None),
            output_tx: broadcast::channel(OUTPUT_CHANNEL_CHUNKS).0,
        }
    }

    /// Spawn `command` under a freshly-opened PTY that THIS adapter owns, with
    /// the [`CommandRedirect`] injected into the child's environment at spawn
    /// time.
    ///
    /// This is the NATIVE-TUI seam the trait was designed around: because the
    /// adapter owns the spawn, it can wire the command-trace shim `LD_PRELOAD`
    /// (or `DYLD_INSERT_LIBRARIES` on macOS) plus `redirect.agent_env()` (the
    /// SINGLE shared redirect-env construction — see
    /// [`ah_running_agent::CommandRedirect::agent_env`]) into the agent process,
    /// so the native TUI's self-exec'd commands route to the redirect target.
    /// This mirrors what `crates/ah-cli/src/agent/start.rs::build_agent_config`
    /// does for the live `ah agent start --agent <native>` exec path.
    ///
    /// `command`/`args` name the agent binary; `extra_env` is any additional
    /// per-agent environment (e.g. provider keys). The returned adapter reports
    /// `capabilities().command_redirect == true` and owns the child's lifecycle.
    ///
    /// The child inherits the current process environment; then `extra_env`,
    /// then the redirect env, then the shim `LD_PRELOAD` (merged, not
    /// overwritten) are layered on top. For a static agent, the keys
    /// [`agentharborfs_static_preload_guard`] strips are left out of both the
    /// inherited environment and `extra_env`.
    ///
    /// Unix-only. The Windows analogue requires a ConPTY-based spawn plus the
    /// `pre_exec`-less setup-controlling-terminal path — tracked separately
    /// under Windows-support milestones. Until then the Windows build gets a
    /// stub `spawn` that returns an `Unsupported` error so callers surface a
    /// clear signal instead of the compile failing on `pre_exec` /
    /// `IntoRawFd`.
    #[cfg(unix)]
    pub fn spawn(
        session_id: impl Into<String>,
        command: impl AsRef<std::ffi::OsStr>,
        args: &[String],
        extra_env: &[(String, String)],
        redirect: CommandRedirect,
    ) -> anyhow::Result<Self> {
        Self::spawn_in(session_id, command, args, extra_env, redirect, None)
    }

    /// [`Self::spawn`] with the agent started in `working_dir` (the OS cwd and
    /// `$PWD`, see `ah_core::child_working_dir`) instead of this process's
    /// working directory.
    #[cfg(unix)]
    pub fn spawn_in(
        session_id: impl Into<String>,
        command: impl AsRef<std::ffi::OsStr>,
        args: &[String],
        extra_env: &[(String, String)],
        redirect: CommandRedirect,
        working_dir: Option<&Path>,
    ) -> anyhow::Result<Self> {
        use std::os::unix::process::CommandExt;

        let session_id = session_id.into();

        // Open a PTY the adapter owns end-to-end.
        let pair = ah_recorder::create_pty_pair(80, 24)?;
        // Dup the slave for the child's stdio; keep `pair.slave` owned here so it
        // is closed once the child holds its own dup'd copies (after fork/exec).
        let slave_for_child = ah_recorder::dup_fd(&pair.slave)?;

        // Attach the PTY slave as the child's controlling terminal + stdio.
        let child_slave_raw = std::os::fd::IntoRawFd::into_raw_fd(slave_for_child);

        // SBI-M4b gate: when the agent binary is LD_PRELOAD-immune (static /
        // static-pie / Go — no `PT_INTERP`, so the command-trace shim never
        // loads into it and cannot interpose its OWN tool-command `execve`) AND
        // remote command routing is active (`CommandRedirect::Remote`) AND
        // allowlist mode is on (`AH_CMDTRACE_ALLOWLIST_SOCKET` present), route
        // the launch through the `ah agent static-supervise` ptrace
        // execve-supervisor instead of spawning the agent directly. The
        // supervisor becomes THIS spawn's PTY child (session leader) and forks
        // the agent as a traced child inheriting fds 0/1/2; it does the SAME
        // controlling-terminal setup via `--pty-slave-fd`. Dynamically-linked
        // agents (the overwhelming majority) skip this entirely and keep the
        // byte-identical direct-spawn + `pre_exec` path below.
        // @spec specs/Static-Binary-Command-Interception.md (SBI-M4b)
        let supervise = static_supervise_wrap(command.as_ref(), args, &redirect, child_slave_raw);

        // SBI-M4b sibling — AgentHarborFS static-binary LEAK guard. When the agent is
        // LD_PRELOAD-immune and an agentharborfs-interpose preload was injected for it,
        // explicitly or by inheritance, that preload is a NO-OP and the agent's file
        // writes would silently leak to the host FS. Either translate to the in-tracee
        // H5 file interpose (hybrid) or fail loud (never leak). Dynamic agents →
        // `None`, unchanged.
        // @spec specs/Static-Binary-Command-Interception.md (SBI-M4b sibling)
        let agentharborfs_guard = agentharborfs_static_preload_guard(command.as_ref(), extra_env);
        if let Some(guard) = &agentharborfs_guard {
            if let Some(msg) = &guard.error {
                return Err(anyhow::anyhow!("{msg}"));
            }
        }

        let mut cmd = match &supervise {
            Some((ah_bin, supervise_args)) => {
                let mut c = std::process::Command::new(ah_bin);
                c.args(supervise_args);
                c
            }
            None => {
                let mut c = std::process::Command::new(command.as_ref());
                c.args(args);
                c
            }
        };

        // Base env: extra per-agent vars, then the single-sourced redirect env
        // (redirect socket + passthrough marker + shim `LD_PRELOAD` merge). The
        // shim preload is merged against whatever preload the parent process
        // already carries so an FS-interpose shim (if present) is preserved.
        // (For the static-supervise path the `LD_PRELOAD` shim is harmless: the
        // static agent ignores it; the routing comes from the supervisor.)
        // Apply the AgentHarborFS static guard: skip the no-op preload / stale
        // AGENTHARBORFS_* markers it flagged for removal, and add the translated H5
        // in-tracee interpose env. For dynamic agents `agentharborfs_guard` is `None`
        // and these loops are byte-identical to before.
        let (guard_remove, guard_add): (&[String], &[(String, String)]) = match &agentharborfs_guard
        {
            Some(g) => (&g.remove_keys, &g.add_env),
            None => (&[], &[]),
        };
        // A flagged key must not reach the child by inheritance either: `Command`
        // passes this process's environment on unless the key is removed
        // (https://doc.rust-lang.org/std/process/struct.Command.html#method.env_remove).
        for k in guard_remove {
            cmd.env_remove(k);
        }
        for (k, v) in extra_env {
            if guard_remove.iter().any(|rk| rk == k) {
                continue;
            }
            cmd.env(k, v);
        }
        for (k, v) in guard_add {
            cmd.env(k, v);
        }
        // The command-trace shim is merged onto this process's own preload. When
        // the guard strips the native preload, the agentharborfs shim is dropped
        // from that base as well, and the rest of the inherited preload is kept.
        let inherited_preload = std::env::var(native_preload_var()).unwrap_or_default();
        let base_preload = if guard_remove.iter().any(|k| k == native_preload_var()) {
            let kept = without_agentharborfs_shim(&inherited_preload);
            if !kept.is_empty() {
                cmd.env(native_preload_var(), &kept);
            }
            kept
        } else {
            inherited_preload
        };
        for (k, v) in command_redirect_agent_env(&redirect, &base_preload) {
            cmd.env(k, v);
        }
        if let Some(working_dir) = working_dir {
            ah_core::child_working_dir::set_child_working_dir(&mut cmd, working_dir);
        }

        if supervise.is_none() {
            // Direct path: the AGENT is the PTY child and does the
            // controlling-terminal setup in its `pre_exec`. For the supervised
            // path the `ah agent static-supervise` process does the identical
            // setup itself (via `--pty-slave-fd`), so no `pre_exec` here.
            unsafe {
                cmd.pre_exec(move || {
                    // Establishes a new session, makes the slave the controlling
                    // terminal, and dup2's it onto stdin/stdout/stderr.
                    ah_recorder::setup_controlling_terminal(child_slave_raw)
                });
            }
        }

        let child = cmd.spawn().map_err(|e| {
            anyhow::anyhow!(
                "failed to spawn PTY agent {command:?}: {e}",
                command = command.as_ref()
            )
        })?;

        // Parent no longer needs the slave; the child holds dup'd copies.
        drop(pair.slave);

        // A reader (pumped into the output buffer) and a writer (handed to the
        // adapter for `send_input`) on TWO descriptors of the master, never one
        // `tokio::fs::File` split in two. Such a File keeps one state for both
        // directions: a write that lands while a read is in flight discards
        // that read's data and seeks before writing, which a PTY refuses, so
        // output was lost and a write could stall behind the read loop.
        // `PtyMasterHandle::from_owned_fd` makes the master non-blocking; the
        // flag lives on the open file description, which the dup shares.
        let writer_fd = ah_recorder::dup_fd(&pair.master)?;
        let master = ah_recorder::PtyMasterHandle::from_owned_fd(pair.master)?;
        let (mut reader, _unused_writer) = master.split();
        let writer = tokio::fs::File::from_std(std::fs::File::from(writer_fd));

        let (events_tx, _) = broadcast::channel(256);
        let output_buffer = Arc::new(TokioMutex::new(VecDeque::with_capacity(
            OUTPUT_BUFFER_BYTES,
        )));

        // Pump PTY output into the rolling buffer so `is_at_prompt`/tests can
        // observe what the agent produced.
        let buf_for_task = Arc::clone(&output_buffer);
        let (output_tx, _) = broadcast::channel(OUTPUT_CHANNEL_CHUNKS);
        let output_tx_for_task = output_tx.clone();
        let reader_task = tokio::spawn(async move {
            let mut chunk = [0u8; 4096];
            loop {
                match reader.read(&mut chunk).await {
                    Ok(0) => break,
                    Ok(n) => {
                        let mut buf = buf_for_task.lock().await;
                        for &b in &chunk[..n] {
                            if buf.len() == OUTPUT_BUFFER_BYTES {
                                buf.pop_front();
                            }
                            buf.push_back(b);
                        }
                        drop(buf);
                        // No subscriber is not an error.
                        let _ = output_tx_for_task.send(chunk[..n].to_vec());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            session_id,
            writer: Arc::new(TokioMutex::new(Box::new(writer) as PtyWriter)),
            events_tx,
            output_buffer,
            watcher_task: TokioMutex::new(None),
            exited: Arc::new(TokioMutex::new(false)),
            exit_signal: Arc::new(Notify::new()),
            exit_code: Arc::new(TokioMutex::new(0)),
            command_redirect_capable: true,
            active_redirect: TokioMutex::new(redirect),
            child: TokioMutex::new(Some(SpawnedChild {
                child,
                reader_task: Some(reader_task),
            })),
            question_agent: None,
            screen_size: TokioMutex::new(crate::native_tui_question::ScreenSize::default()),
            parked_question: TokioMutex::new(None),
            session: TokioMutex::new(None),
            output_tx,
        })
    }

    /// Windows stub for [`PtyRunningAgent::spawn`]. See the unix impl above
    /// for the intended semantics; a ConPTY-based equivalent lives under
    /// Windows-support work items.
    #[cfg(not(unix))]
    pub fn spawn(
        _session_id: impl Into<String>,
        _command: impl AsRef<std::ffi::OsStr>,
        _args: &[String],
        _extra_env: &[(String, String)],
        _redirect: CommandRedirect,
    ) -> anyhow::Result<Self> {
        Err(anyhow::anyhow!(
            "PtyRunningAgent::spawn is not yet implemented on this platform (needs ConPTY-based spawn)"
        ))
    }

    /// Windows stub for [`PtyRunningAgent::spawn_in`].
    #[cfg(not(unix))]
    pub fn spawn_in(
        session_id: impl Into<String>,
        command: impl AsRef<std::ffi::OsStr>,
        args: &[String],
        extra_env: &[(String, String)],
        redirect: CommandRedirect,
        _working_dir: Option<&Path>,
    ) -> anyhow::Result<Self> {
        Self::spawn(session_id, command, args, extra_env, redirect)
    }

    /// The [`CommandRedirect`] currently injected into the owned spawn. For
    /// `new`-constructed instances this is always [`CommandRedirect::Local`].
    pub async fn active_redirect(&self) -> CommandRedirect {
        self.active_redirect.lock().await.clone()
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
        drop(buf);
        let _ = self.output_tx.send(bytes.to_vec());
    }

    /// Subscribe to the agent's terminal output from now on, chunk by chunk.
    pub fn subscribe_output(&self) -> broadcast::Receiver<Vec<u8>> {
        self.output_tx.subscribe()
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

    // --------------------------------------------------------------------
    // Native-TUI question pipe (Agent-Question-Automation M12).
    //
    // Emulate the PTY screen -> recognize the on-screen question -> park via the
    // M4 seam -> deliver the answer -> drive keystrokes into the PTY ->
    // confirm_landed on the re-read screen -> resume.
    // --------------------------------------------------------------------

    /// Thread the [`QuestionAgent`] identity used to pick the native-TUI question
    /// recognizer into this adapter (builder form). Without it the question pipe
    /// is inert.
    pub fn with_question_agent(mut self, agent: QuestionAgent) -> Self {
        self.question_agent = Some(agent);
        self
    }

    /// Update the emulated terminal geometry the native-TUI recognizer runs
    /// against to the agent's ACTUAL PTY size (M13 screen-size-adaptive). Call on
    /// spawn and whenever the PTY is resized so recognition/confirmation follow
    /// the real geometry rather than the 80x24 fallback.
    pub async fn set_screen_size(&self, cols: u16, rows: u16) {
        *self.screen_size.lock().await = crate::native_tui_question::ScreenSize::new(cols, rows);
    }

    /// The [`QuestionAgent`] identity threaded into this adapter, if any.
    pub fn question_agent(&self) -> Option<QuestionAgent> {
        self.question_agent
    }

    /// Attach the M4 [`Session`] the question pipe parks/releases through. The
    /// session's lifecycle sink is what turns a recognized native-TUI question
    /// into the first-class `SessionAwaitingInput` + `AgentQuestion` timeline
    /// events (via [`Session::await_question`]) and records the
    /// `SessionResumed{deliverer}` continuation on a confirmed answer.
    pub async fn set_session(&self, session: SharedSession) {
        *self.session.lock().await = Some(session);
    }

    /// Emulate the rolling PTY output into a settled vt100 screen and run this
    /// agent's native-TUI recognizer against it. Returns the recognized question,
    /// or `None` when no question layout is on the settled screen (or no
    /// [`QuestionAgent`] identity was threaded in).
    ///
    /// This is the agent-idle-boundary detection call: the caller invokes it once
    /// the PTY output has settled (see the daemon's quiet/idle detection).
    pub async fn detect_question(
        &self,
    ) -> Option<ah_scenario_format::agent_question::tui::RecognizedQuestion> {
        let agent = self.question_agent?;
        let buffer = self.current_buffer().await;
        let size = *self.screen_size.lock().await;
        recognize_from_bytes(agent, &buffer, size)
    }

    /// The question the session is currently parked on, if any.
    pub async fn parked_question(&self) -> Option<ParkedQuestion> {
        self.parked_question.lock().await.clone()
    }

    /// Detect a native-TUI question on the settled screen and **park** the
    /// session on it under `request` (Agent-Question-Automation M12).
    ///
    /// On a hit this:
    /// 1. Records the parked state (so a delivered answer can be routed back).
    /// 2. Emits [`SessionEvent::AgentQuestion`] on the event channel so PTY
    ///    subscribers (the TUI/WebUI cards, analytics) see the blocking question.
    /// 3. If an M4 [`Session`] is attached, parks through
    ///    [`Session::await_question`] so the generic `SessionAwaitingInput` +
    ///    first-class `AgentQuestion` timeline events are emitted identically to
    ///    the ACP path.
    ///
    /// Returns the recognized question, or `None` when nothing is detected.
    pub async fn park_question(
        &self,
        request: impl Into<String>,
    ) -> Option<ah_scenario_format::agent_question::tui::RecognizedQuestion> {
        let recognized = self.detect_question().await?;
        let request = request.into();
        let (kind, options) = recognized_to_contract(&recognized);

        *self.parked_question.lock().await = Some(ParkedQuestion {
            request: request.clone(),
            recognized: recognized.clone(),
        });

        // Park through the M4 seam when a Session is attached (emits
        // SessionAwaitingInput + the contract AgentQuestion via the lifecycle
        // sink). This reuses the exact same park machinery as the ACP path.
        if let Some(session) = self.session.lock().await.as_ref() {
            session.lock().await.await_question(
                request.clone(),
                kind,
                recognized.prompt.clone(),
                &options,
            );
        }

        // Also surface the question on this adapter's event channel so PTY-level
        // subscribers observe the park even without a Session attached.
        self.emit(SessionEvent::AgentQuestion {
            request,
            kind,
            prompt: recognized.prompt.clone(),
            options,
            ts: Utc::now(),
        });

        Some(recognized)
    }

    /// Deliver `answer` to the parked native-TUI question: compute the answering
    /// keystrokes with [`drive`] + [`keystrokes_to_bytes`], inject them into the
    /// PTY, re-read the settled screen to [`QuestionDriver::confirm_landed`], and
    /// on confirmation un-park + resume (Agent-Question-Automation M12).
    ///
    /// `deliverer` records who answered (human / Manager) so a Manager release
    /// counts as a `manager_resume` prevented halt when a [`Session`] is attached.
    ///
    /// Returns `Ok(true)` when the answer was confirmed to have landed on the
    /// re-read screen, `Ok(false)` when the keystrokes were injected but the
    /// re-read screen did not confirm the selection (the park is left in place so
    /// the caller can retry), and an error only when the injection write failed
    /// or no question is parked.
    pub async fn deliver_answer(
        &self,
        answer: &str,
        deliverer: SessionDeliverer,
    ) -> RunningAgentResult<bool> {
        let parked = self.parked_question.lock().await.clone().ok_or_else(|| {
            RunningAgentError::not_supported("no native-TUI question is parked to answer")
        })?;

        let spec = answer_to_question_spec(&parked.recognized, answer);
        let confirmed = self.inject_and_confirm(&parked, &spec).await?;
        if confirmed {
            self.resume_parked(deliverer).await;
        }
        Ok(confirmed)
    }

    /// Compute the answering keystrokes for a parked question + delivered answer,
    /// without injecting them. Exposed so callers/tests can assert the exact
    /// bytes the pipe will write into the PTY.
    pub async fn answer_keystroke_bytes(&self, answer: &str) -> Option<Vec<u8>> {
        let parked = self.parked_question.lock().await.clone()?;
        let spec = answer_to_question_spec(&parked.recognized, answer);
        Some(keystrokes_to_bytes(&drive(&parked.recognized, &spec)))
    }

    /// Inject the answering keystrokes for `spec` and confirm the selection from
    /// the re-read screen. Shared by [`Self::deliver_answer`] and
    /// [`RunningAgent::respond_to_permission`].
    async fn inject_and_confirm(
        &self,
        parked: &ParkedQuestion,
        spec: &QuestionSpec,
    ) -> RunningAgentResult<bool> {
        let keystrokes = drive(&parked.recognized, spec);
        let bytes = keystrokes_to_bytes(&keystrokes);
        // Inject via the PTY input seam (not the Prompt path — these are raw
        // terminal keystrokes, not a typed message).
        self.send_input(AgentInput::Keystrokes(bytes)).await?;
        // Poll the re-read screen until the selection is confirmed (the agent's
        // redraw is asynchronous): the cursor lands on the target option or the
        // question advances off screen. Bounded so a genuinely-unconfirmed answer
        // returns instead of hanging.
        let deadline = std::time::Instant::now() + CONFIRM_TIMEOUT;
        loop {
            if self.confirm_answer_landed(parked, spec).await {
                return Ok(true);
            }
            if std::time::Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Re-read the settled screen and confirm the delivered answer took effect:
    /// for a choice list, [`QuestionDriver::confirm_landed`] verifies the cursor
    /// landed on the target option; a question that is no longer on screen (the
    /// agent accepted the answer and advanced) is likewise treated as confirmed.
    async fn confirm_answer_landed(&self, parked: &ParkedQuestion, spec: &QuestionSpec) -> bool {
        let Some(agent) = self.question_agent else {
            return false;
        };
        let buffer = self.current_buffer().await;
        let size = *self.screen_size.lock().await;
        let parser = crate::native_tui_question::screen_from_bytes(&buffer, size);
        let driver = QuestionDriver::new(agent);
        // The question advanced off-screen -> the answer was accepted.
        if driver.detect(parser.screen()).is_none() {
            return true;
        }
        // Still on screen: for a choice answer, confirm the cursor landed on the
        // target option; otherwise (free-form/confirmation still pending) treat
        // the un-advanced screen as not-yet-confirmed.
        match target_focus_index(
            &parked.recognized,
            spec_answer_label(spec).as_deref().unwrap_or(""),
        ) {
            Some(idx) => driver.confirm_landed(parser.screen(), idx),
            None => false,
        }
    }

    /// Un-park and resume after a confirmed answer. Clears the parked state and,
    /// when a [`Session`] is attached, emits `SessionResumed{deliverer}` through
    /// the M4 resume transition so the continuation is counted by the
    /// Prevented-Halts metric (a Manager release => one `manager_resume`).
    async fn resume_parked(&self, deliverer: SessionDeliverer) {
        *self.parked_question.lock().await = None;
        if let Some(session) = self.session.lock().await.as_ref() {
            session.lock().await.resume(deliverer);
        }
    }
}

/// The single target option label for a choice answer spec, used to confirm the
/// cursor landed on the intended option.
fn spec_answer_label(spec: &QuestionSpec) -> Option<String> {
    spec.expected_answer
        .option_labels
        .as_ref()
        .and_then(|l: &Vec<String>| l.first().cloned())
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

/// Reap a (typically already-killed) child without blocking the async runtime.
///
/// Polls `try_wait` on a short interval so a current-thread tokio runtime is
/// never parked on a synchronous `wait()`. Returns the child's exit code (or the
/// signal-derived `-1` when there is none). Bounded so a pathological unreapable
/// child cannot hang `stop`/drop forever.
async fn reap_child(child: &mut std::process::Child) -> i32 {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.code().unwrap_or(-1),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    return -1;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            Err(_) => return -1,
        }
    }
}

/// The env-var carrying the preload library on this platform.
fn native_preload_var() -> &'static str {
    if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    }
}

/// Locate the command-trace shim cdylib for injection into a PTY-spawned agent.
///
/// Mirrors the search order used by
/// `crates/ah-cli/src/agent/start.rs::find_command_trace_shim` but is
/// self-contained so `ah-agents` need not depend on `ah-cli`:
/// 1. `AH_CMDTRACE_SHIM_PATH` (explicit override — the same var the integration
///    tests set).
/// 2. The shim already loaded into this process
///    ([`ah_command_trace_proto::shim_artifact::loaded_in_process`]), so an
///    agent started under a session's shim loads that one copy
///    (`specs/Command-Execution-Tracing.md`, "Several copies of the shim").
/// 3. Sibling / `lib` / `deps` directories of the current executable.
fn find_command_trace_shim() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("AH_CMDTRACE_SHIM_PATH") {
        let candidate = PathBuf::from(path);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(loaded) = ah_command_trace_proto::shim_artifact::loaded_in_process() {
        return Some(loaded);
    }

    let mut search_dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            search_dirs.push(dir.to_path_buf());
            if let Some(parent) = dir.parent() {
                search_dirs.push(parent.to_path_buf());
                search_dirs.push(parent.join("lib"));
                search_dirs.push(parent.join("deps"));
            }
        }
    }

    // Artifact naming is owned by `ah_command_trace_proto::shim_artifact` so this
    // scan agrees with the CLI launcher and the proxy — in particular it now
    // recognizes the Windows cdylib (`ah_command_trace_shim.dll`), which the
    // previous `lib`-prefixed `.so`/`.dylib` test could never match.
    search_dirs
        .iter()
        .find_map(|dir| ah_command_trace_proto::shim_artifact::find_in_dir(dir))
}

/// Build the SINGLE-SOURCE set of environment overrides that make an agent
/// process route its intercepted (self-exec'd) commands to a
/// [`CommandRedirect`] target.
///
/// This is the one construction of the native command-redirection env, shared
/// by two callers so the native TUI's redirect DECISION + injection is defined
/// once on top of [`CommandRedirect`]:
///
/// * [`PtyRunningAgent::spawn`] — the `RunningAgent`/PTY seam, which owns the
///   agent's PTY and bakes this env into the child at spawn time.
/// * `crates/ah-cli/src/agent/start.rs::build_agent_config` — the live native
///   `ah agent start --agent <native>` exec-replace path used by
///   `ah ssh --agent <native>`. That path cannot open a second PTY (it runs
///   INSIDE `ah agent record`, which already owns the one PTY), so it stays
///   exec-replace; but it now sources this redirect env from the same builder,
///   through the same [`CommandRedirect`] object.
///
/// The returned vec contains, in order:
/// 1. `redirect.agent_env()` — the `AH_REMOTE_COMMAND_EXEC_SOCKET` selection
///    hook (empty for [`CommandRedirect::Local`]).
/// 2. `AH_CMDTRACE_PASSTHROUGH=1` — the marker the shim's rewrite hook consults.
/// 3. `(<preload var>, merged)` — the command-trace shim prepended onto
///    `existing_preload` (merging, not overwriting, any preload already present
///    such as an FS-interpose shim), IF the shim can be located.
///
/// `existing_preload` is the base value to merge the shim onto: the caller
/// supplies the correct base (the agent-config's pending preload for the native
/// path, so a remote session's FS-interpose shim is preserved; the parent
/// process env for the PTY-spawn path). When the shim cannot be found the
/// preload entry is omitted and the agent runs without self-exec rewriting.
pub fn command_redirect_agent_env(
    redirect: &CommandRedirect,
    existing_preload: &str,
) -> Vec<(String, String)> {
    let mut env = redirect.agent_env();
    // Passthrough marker consumed by the shim's rewrite hook.
    env.push(("AH_CMDTRACE_PASSTHROUGH".to_string(), "1".to_string()));
    match find_command_trace_shim() {
        Some(shim_path) => {
            let merged = prepend_path_entry(existing_preload, &shim_path);
            env.push((native_preload_var().to_string(), merged));
        }
        None => {
            debug!("command-trace shim not found; agent will not rewrite self-exec commands");
        }
    }
    env
}

/// SBI-M4b: decide whether the PTY-spawned agent must be routed through the `ah
/// agent static-supervise` ptrace execve-supervisor, and if so build the wrapped
/// `(ah_bin, args)`.
///
/// Returns `Some((ah, ["agent","static-supervise","--pty-slave-fd",<fd>,"--",
/// <agent>,<args…>]))` IFF ALL hold:
///   * `redirect` is [`CommandRedirect::Remote`] (remote command routing active);
///   * `AH_CMDTRACE_ALLOWLIST_SOCKET` is set (allowlist mode on);
///   * `program` is LD_PRELOAD-immune — no `PT_INTERP` (static / static-pie / Go).
///
/// Otherwise `None`: dynamically-linked agents keep the byte-identical direct
/// spawn. `slave_fd` is the already-open PTY slave the supervisor must adopt as
/// its controlling terminal / stdio (mirrors the direct path's `pre_exec`); it
/// is inherited across exec because the fd is not `CLOEXEC`.
#[cfg(unix)]
fn static_supervise_wrap(
    program: &std::ffi::OsStr,
    args: &[String],
    redirect: &CommandRedirect,
    slave_fd: std::os::fd::RawFd,
) -> Option<(String, Vec<String>)> {
    // Gate: remote routing must be active.
    if !matches!(redirect, CommandRedirect::Remote { .. }) {
        return None;
    }
    // Gate: allowlist mode must be on.
    std::env::var_os("AH_CMDTRACE_ALLOWLIST_SOCKET").filter(|v| !v.is_empty())?;
    // Gate: the agent binary must be LD_PRELOAD-immune (no PT_INTERP), resolving
    // shell-wrapper launch chains (grok ships behind Nix `#!`-script wrappers).
    let program_path = std::path::Path::new(program);
    if !ah_static_inject::is_ld_preload_immune_resolving_wrappers(program_path) {
        return None; // dynamic agent → UNCHANGED direct spawn
    }

    let ah_bin = std::env::var("AH_CMDTRACE_AH_PATH")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::current_exe().ok().map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "ah".to_string());

    // SBI-H4 selection: `AH_STATIC_SYSCALL_INTERCEPTION_METHOD=hybrid` opts into
    // the hybrid inject+body-patch+backstop launcher (`static-hybrid`); anything
    // else (incl. unset) keeps the SHIPPED, DEFAULT external ptrace supervisor
    // (`static-supervise`). Loud fallback to the supervisor / ACP happens INSIDE
    // the hybrid subcommand if arming fails. `ah-cli` resolves the config knob
    // (CLI flag / env / TOML) and exports the canonical env var into this
    // process before launch, so reading the ambient env here is correct.
    let subcommand = static_intercept_subcommand();
    let mut supervise_args = vec![
        "agent".to_string(),
        subcommand.to_string(),
        "--pty-slave-fd".to_string(),
        slave_fd.to_string(),
        "--".to_string(),
        program.to_string_lossy().into_owned(),
    ];
    supervise_args.extend(args.iter().cloned());
    Some((ah_bin, supervise_args))
}

/// SBI-H4: pick the static-interception subcommand from the canonical
/// `AH_STATIC_SYSCALL_INTERCEPTION_METHOD` env var.
///
/// `hybrid` ⇒ the inject+body-patch+seccomp-backstop launcher (`static-hybrid`);
/// `supervisor` / unset / anything else ⇒ the SHIPPED, DEFAULT external ptrace
/// execve-supervisor (`static-supervise`). Keeping the default at the supervisor
/// is the regression guarantee: dynamic agents never reach here at all, and
/// static agents keep the proven supervisor unless hybrid is explicitly opted in.
///
/// The value is exported by `ah-cli` after it resolves the
/// `static-syscall-interception-method` config knob (CLI flag > env > TOML >
/// default `supervisor`). The pre-promotion `AH_STATIC_INTERCEPT` name is kept
/// as a one-line back-compat fallback (deprecated; never released).
///
/// Only callers (`static_supervise_wrap`, `agentharborfs_static_preload_guard`) live
/// behind `#[cfg(unix)]`; gate the helper the same way.
#[cfg(unix)]
fn static_intercept_subcommand() -> &'static str {
    let method = std::env::var("AH_STATIC_SYSCALL_INTERCEPTION_METHOD")
        .ok()
        // Back-compat: the pre-promotion knob (deprecated).
        .or_else(|| std::env::var("AH_STATIC_INTERCEPT").ok());
    match method.as_deref() {
        Some("hybrid") => "static-hybrid",
        _ => "static-supervise",
    }
}

/// SBI-M4b sibling: the AgentHarborFS-interpose static-binary LEAK guard.
///
/// The `--fs-snapshots agentharborfs-interpose` / `ah task --remote` paths inject
/// `LD_PRELOAD=<agentharborfs-interpose-shim>` (+ `AGENTHARBORFS_INTERPOSE_SOCKET`) into the
/// agent so its file syscalls are interposed and forwarded to the AgentHarborFS /
/// remote-FS daemon instead of hitting the host FS (see
/// `ah-cli/src/remote.rs::remote_agent_env` and `ah-cli/src/sandbox.rs`). But
/// LD_PRELOAD is a no-op on an LD_PRELOAD-immune (no-`PT_INTERP`,
/// static / static-pie / Go) agent — grok is the concrete case — so the shim
/// silently never loads and the static agent's writes LEAK to the host FS while
/// the harness believes interposition is active.
///
/// This inspects the environment the agent is spawned with — this process's
/// environment, which the child inherits, overridden by `extra_env` — for that
/// interposition request and, ONLY when the resolved agent binary is
/// LD_PRELOAD-immune (mirroring `static_supervise_wrap`'s gate so dynamic
/// agents are byte-identical), returns an [`AgentHarborFsStaticGuard`]
/// describing what to do instead of silently leaking. The inherited half
/// matters because a task's variables now reach a launcher through its
/// multiplexer pane's environment rather than its argv
/// (`ah_core::agent_executor::AgentExecutor::agent_command_env`), and an
/// `ah` running under the shim passes the shim on to what it starts.
///
/// Interposition counts as requested when either holds:
///
/// * `extra_env` sets a non-empty `AGENTHARBORFS_INTERPOSE_SOCKET`: the
///   caller named the endpoint for this agent (`remote_agent_env`, the
///   sandbox);
/// * the agent's environment carries a non-empty
///   `AGENTHARBORFS_INTERPOSE_SOCKET` **and** a library-insert variable
///   ([`LIBRARY_INSERT_VARS`]: `LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`) naming
///   the agentharborfs-interpose shim, from either source. That pair is what
///   interposes a dynamic agent: the shim connects to that socket, and without
///   it the shim skips its handshake. An inherited socket alone requests
///   nothing: hosts that run the AgentHarborFS daemon export it to every
///   process as configuration (`nix/nixos-modules/agentharborfs-daemon.nix`,
///   `environment.variables`), with no shim loaded.
///
/// Once interposition is requested, the keys the shim would have consumed are
/// stripped wherever they come from ([`AgentHarborFsStaticGuard::remove_keys`]),
/// and the socket and workspace root are taken from the same environment:
///
/// * **hybrid method selected** (`AH_STATIC_SYSCALL_INTERCEPTION_METHOD=hybrid`):
///   the no-op preload is dropped and the AgentHarborFS socket is translated into the
///   in-tracee H5 file-interpose env (`AH_H5_FS_INTERPOSE_SOCKET` +
///   `AH_H5_FS_INTERPOSE_PREFIX`) so the hybrid launcher's body-patched
///   openat/unlinkat/renameat/mkdirat sites forward mutations to the same
///   endpoint from in-process (see `hybrid_launcher::run_hybrid_launch`).
/// * **otherwise** (supervisor default / no hybrid): [`AgentHarborFsStaticGuard::error`]
///   is set — the caller MUST fail loud rather than run the agent with a
///   silently-ignored preload (never leak).
///
/// Returns `None` for a dynamic agent, or when no interposition is requested
/// (nothing to guard) — both keep the byte-identical existing behavior.
#[cfg(unix)]
#[derive(Debug, Default)]
pub struct AgentHarborFsStaticGuard {
    /// Env entries the agent must NOT receive (the no-op preload + the remote
    /// AGENTHARBORFS_* markers the shim would have consumed), whether
    /// `extra_env` sets them or the agent would inherit them: the spawn skips
    /// them in `extra_env` and removes them from what the child inherits.
    pub remove_keys: Vec<String>,
    /// Env entries to ADD (the translated H5 in-tracee interpose config).
    pub add_env: Vec<(String, String)>,
    /// When set, the caller must FAIL LOUD with this message instead of running
    /// the agent (no silent leak; the selected method cannot interpose a static
    /// agent's file I/O).
    pub error: Option<String>,
}

/// The loader variables that insert a library into every process started with
/// them: `LD_PRELOAD` for the ELF dynamic loader (ld.so(8),
/// <https://man7.org/linux/man-pages/man8/ld.so.8.html>) and
/// `DYLD_INSERT_LIBRARIES` for Apple's dyld (dyld(1),
/// <https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man1/dyld.1.html>).
///
/// [`agentharborfs_static_preload_guard`] reads both on every platform: either
/// one naming the agentharborfs-interpose shim is a request for interposition,
/// and neither loads anything into a static agent.
#[cfg(unix)]
pub const LIBRARY_INSERT_VARS: [&str; 2] = ["LD_PRELOAD", "DYLD_INSERT_LIBRARIES"];

/// The endpoint the agentharborfs-interpose shim connects to.
#[cfg(unix)]
const AGENTHARBORFS_INTERPOSE_SOCKET: &str = "AGENTHARBORFS_INTERPOSE_SOCKET";

/// The AgentHarborFS keys only the shim consumes (`remote_agent_env` sets all
/// three), which a static agent must not carry once its preload is dropped.
#[cfg(unix)]
const AGENTHARBORFS_SHIM_KEYS: [&str; 3] = [
    AGENTHARBORFS_INTERPOSE_SOCKET,
    "AGENTHARBORFS_INTERPOSE_REMOTE",
    "AGENTHARBORFS_INTERPOSE_ALLOWLIST",
];

/// Whether a library-insert value names the agentharborfs-interpose shim
/// (`libagentharborfs_interpose_shim.so`, `.dylib`, ...).
#[cfg(unix)]
fn names_agentharborfs_shim(value: &str) -> bool {
    value.to_ascii_lowercase().contains("agentharborfs_interpose")
}

/// `preload` (a `:`-separated library-insert list) without the entries that name
/// the agentharborfs-interpose shim, keeping every other library in its order.
#[cfg(unix)]
fn without_agentharborfs_shim(preload: &str) -> String {
    preload
        .split(':')
        .filter(|entry| !entry.is_empty() && !names_agentharborfs_shim(entry))
        .collect::<Vec<_>>()
        .join(":")
}

/// See [`AgentHarborFsStaticGuard`]. The agent's environment is this process's
/// environment (which [`std::process::Command`] passes to a child unless told
/// otherwise) overridden by `extra_env`.
#[cfg(unix)]
pub fn agentharborfs_static_preload_guard(
    program: &std::ffi::OsStr,
    extra_env: &[(String, String)],
) -> Option<AgentHarborFsStaticGuard> {
    agentharborfs_static_preload_guard_with_inherited(program, extra_env, |key| {
        std::env::var_os(key)
    })
}

/// [`agentharborfs_static_preload_guard`] with the inherited environment read
/// through `inherited` (a lookup by name) instead of from this process.
#[cfg(unix)]
fn agentharborfs_static_preload_guard_with_inherited(
    program: &std::ffi::OsStr,
    extra_env: &[(String, String)],
    inherited: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<AgentHarborFsStaticGuard> {
    // An explicit entry is the one the guard has always read (the first of its
    // name); it overrides the inherited value, as `Command::env` does.
    let explicit = |key: &str| extra_env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
    // The value the agent receives for `key`, and whether it is inherited. An
    // inherited value that is not UTF-8 is read lossily, as the guard's own
    // fields are strings; the shim's name survives that.
    let agent_value = |key: &str| -> Option<(String, bool)> {
        match explicit(key) {
            Some(value) => Some((value.to_string(), false)),
            None => inherited(key).map(|value| (value.to_string_lossy().into_owned(), true)),
        }
    };

    // The library-insert variables that would load the shim into a dynamic agent.
    let shim_inserts: Vec<(&str, bool)> = LIBRARY_INSERT_VARS
        .iter()
        .filter_map(|&key| {
            agent_value(key)
                .filter(|(value, _)| names_agentharborfs_shim(value))
                .map(|(_, is_inherited)| (key, is_inherited))
        })
        .collect();
    let (agentharborfs_socket, socket_inherited) =
        match agent_value(AGENTHARBORFS_INTERPOSE_SOCKET).filter(|(sock, _)| !sock.is_empty()) {
            // Set for this agent explicitly: interposition is EXPECTED (the
            // caller names the endpoint only for an interposed agent).
            Some((sock, false)) => (sock, false),
            // Inherited: expected only together with the shim (see above).
            Some((sock, true)) if !shim_inserts.is_empty() => (sock, true),
            // No agentharborfs interpose configured for this agent → nothing to guard.
            _ => return None,
        };

    // Gate (mirrors `static_supervise_wrap`): only an LD_PRELOAD-immune agent is
    // at risk; dynamic agents load the shim normally → byte-identical, no guard.
    if !ah_static_inject::is_ld_preload_immune_resolving_wrappers(std::path::Path::new(program)) {
        return None;
    }

    // Keys the no-op preload path would have set; strip them, explicit or
    // inherited, so a static agent never carries a preload it silently ignores
    // while we claim interposition. An explicit native preload is stripped
    // whatever it names, as before.
    let native_preload_explicit = explicit(native_preload_var()).map(|_| native_preload_var());
    let mut remove_keys: Vec<String> = Vec::new();
    for key in native_preload_explicit
        .into_iter()
        .chain(shim_inserts.iter().map(|(key, _)| *key))
        .chain(
            AGENTHARBORFS_SHIM_KEYS
                .iter()
                .copied()
                .filter(|&key| agent_value(key).is_some()),
        )
    {
        if !remove_keys.iter().any(|k| k == key) {
            remove_keys.push(key.to_string());
        }
    }

    // The interpose PREFIX confines which paths the in-tracee H5 policy
    // redirects. `remote_agent_env` uses `AGENTHARBORFS_INTERPOSE_ALLOWLIST=*` (all
    // paths); the H5 policy needs a concrete prefix, so prefer a workspace root
    // if one was provided (an explicit one first), else fall back to "/" (all
    // absolute paths) to preserve the allowlist=* intent.
    const PREFIX_KEYS: [&str; 2] = [
        "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT",
        "AH_H5_FS_INTERPOSE_PREFIX",
    ];
    let prefix = match extra_env.iter().find(|(k, _)| PREFIX_KEYS.contains(&k.as_str())) {
        Some((_, value)) => Some(value.clone()),
        None => PREFIX_KEYS.iter().find_map(|&key| {
            inherited(key)
                .map(|value| value.to_string_lossy().into_owned())
                .filter(|value| !value.is_empty())
        }),
    }
    .filter(|v| !v.is_empty())
    .unwrap_or_else(|| "/".to_string());

    if static_intercept_subcommand() == "static-hybrid" {
        // Route the static agent's file mutations to the SAME endpoint via the
        // in-tracee H5 body-patch. The hybrid launcher reads these from the
        // inherited env.
        Some(AgentHarborFsStaticGuard {
            remove_keys,
            add_env: vec![
                (
                    "AH_H5_FS_INTERPOSE_SOCKET".to_string(),
                    agentharborfs_socket,
                ),
                ("AH_H5_FS_INTERPOSE_PREFIX".to_string(), prefix),
            ],
            error: None,
        })
    } else {
        // Supervisor default (or any non-hybrid method): the exec-only ptrace
        // supervisor cannot interpose file syscalls in-process, and the preload
        // is a no-op on a static binary. Refuse rather than leak to the host.
        // Name what asked for interposition, and say so when the agent would
        // only have inherited it: nothing on the launch command shows it then.
        let mut requested_by = vec![AGENTHARBORFS_INTERPOSE_SOCKET];
        requested_by.extend(shim_inserts.iter().map(|(key, _)| *key));
        let inherited_note = if socket_inherited || shim_inserts.iter().any(|(_, i)| *i) {
            ", inherited from the launching process's environment"
        } else {
            ""
        };
        Some(AgentHarborFsStaticGuard {
            remove_keys,
            add_env: Vec::new(),
            error: Some(format!(
                "AgentHarborFS file-interposition ({} set{inherited_note}) was requested for a \
                 static / LD_PRELOAD-immune agent ({program:?}), but LD_PRELOAD cannot load the \
                 agentharborfs-interpose shim into it — its file writes would LEAK to the host FS. \
                 The exec-only static supervisor cannot interpose file syscalls in-process. \
                 Re-run with `--static-syscall-interception-method hybrid` (or \
                 `AH_STATIC_SYSCALL_INTERCEPTION_METHOD=hybrid`) so the in-tracee H5 file \
                 policy forwards the agent's file mutations to the AgentHarborFS endpoint.",
                requested_by.join(", ")
            )),
        })
    }
}

/// Prepend `entry` to a `:`-separated path-list value (LD_PRELOAD style),
/// avoiding a leading separator when `existing` is empty and de-duplicating so
/// the shim is not added twice when the base already carries it.
fn prepend_path_entry(existing: &str, entry: &Path) -> String {
    let entry = entry.to_string_lossy();
    if existing.split(':').any(|e| e == entry) {
        return existing.to_string();
    }
    if existing.is_empty() {
        entry.into_owned()
    } else {
        format!("{entry}:{existing}")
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
        // Only spawn-owning instances can honor a redirect (they inject it into
        // the child at spawn time), so advertise `command_redirect` per-instance
        // rather than blanket-`true` on the shared PTY profile. `new`-wrapped
        // instances keep the base profile (`command_redirect: false`).
        AgentCapabilities {
            command_redirect: self.command_redirect_capable,
            ..AgentCapabilities::PTY
        }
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

    async fn respond_to_permission(&self, req_id: &str, allow: bool) -> RunningAgentResult<()> {
        // Native-TUI permission/confirmation handling (Agent-Question-Automation
        // M12): recognize the on-screen prompt, drive the answering keystrokes,
        // and confirm from the re-read screen. A permission prompt is the
        // confirmation-kind case of the question pipe.
        if self.question_agent.is_none() {
            return Err(RunningAgentError::not_supported(
                "PtyRunningAgent: respond_to_permission needs a QuestionAgent identity \
                 (construct via PtyRunningAgent::with_question_agent)",
            ));
        }

        // Park on the prompt if not already parked (idempotent: a prompt the pipe
        // already recognized keeps its parked state).
        if self.parked_question.lock().await.is_none() {
            self.park_question(req_id).await.ok_or_else(|| {
                RunningAgentError::not_supported(
                    "PtyRunningAgent: no permission/question prompt recognized on the current screen",
                )
            })?;
        }

        // allow -> affirm; deny -> reject. A yes/no prompt is driven as y/n; a
        // gate that lists its options gets its allow-once or reject-once option
        // (`answer_to_question_spec`), and a gate offering neither is not driven.
        let answer = if allow { "yes" } else { "no" };
        let confirmed = self.deliver_answer(answer, SessionDeliverer::Human).await?;
        if confirmed {
            Ok(())
        } else {
            Err(RunningAgentError::SendFailed(format!(
                "respond_to_permission({req_id}): injected keystrokes but the re-read screen did \
                 not confirm the response landed"
            )))
        }
    }

    async fn stop(&self) -> RunningAgentResult<()> {
        // If this instance OWNS the spawn, the authoritative way to stop is to
        // kill the child directly; the interrupt-keystroke path is only for
        // `new`-wrapped instances whose process the caller controls.
        //
        // Abort the PTY reader task FIRST. The reader and the input writer are
        // the two halves of one `tokio::fs::File` (via `tokio::io::split`), which
        // serializes access behind a shared lock; leaving the reader's retry loop
        // running would starve any writer use during teardown. Reaping uses a
        // non-blocking `try_wait` poll loop (never a synchronous `wait()`), so a
        // current-thread runtime is not parked.
        if let Some(mut spawned) = self.child.lock().await.take() {
            if let Some(task) = spawned.reader_task.take() {
                task.abort();
            }
            let _ = spawned.child.kill();
            let code = reap_child(&mut spawned.child).await;
            *self.exit_code.lock().await = code;
        } else {
            // `new`-wrapped instance: surface "stop intent" as a best-effort
            // interrupt sequence through the writer. Ignore errors so stop is
            // idempotent.
            let mut writer = self.writer.lock().await;
            let _ = writer.write_all(&[0x04]).await; // Ctrl-D / EOF
            let _ = writer.write_all(&[0x03]).await; // Ctrl-C / SIGINT
            let _ = writer.flush().await;
        }

        // Abort any attached watcher task.
        if let Some(handle) = self.watcher_task.lock().await.take() {
            handle.abort();
        }

        *self.exited.lock().await = true;
        self.exit_signal.notify_waiters();
        Ok(())
    }

    async fn wait_for_exit(&self) -> RunningAgentResult<i32> {
        // For an adapter-owned spawn, poll the child so its natural exit is
        // reaped and its code captured (without blocking the async runtime).
        loop {
            {
                let mut guard = self.child.lock().await;
                if let Some(spawned) = guard.as_mut() {
                    match spawned.child.try_wait() {
                        Ok(Some(status)) => {
                            let code = status.code().unwrap_or(-1);
                            if let Some(mut spawned) = guard.take() {
                                if let Some(task) = spawned.reader_task.take() {
                                    task.abort();
                                }
                            }
                            *self.exit_code.lock().await = code;
                            *self.exited.lock().await = true;
                            self.exit_signal.notify_waiters();
                            return Ok(code);
                        }
                        Ok(None) => {}
                        Err(_) => {}
                    }
                }
            }
            if *self.exited.lock().await {
                return Ok(*self.exit_code.lock().await);
            }
            // Owned child still running: poll on a short interval. Non-owned
            // instances wake only on an explicit `notify_exited`/`stop`.
            if self.command_redirect_capable {
                tokio::select! {
                    _ = self.exit_signal.notified() => {}
                    _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
                }
            } else {
                self.exit_signal.notified().await;
            }
        }
    }

    async fn set_command_redirect(&self, redirect: CommandRedirect) -> RunningAgentResult<()> {
        // Honoring a redirect requires injecting `redirect.agent_env()` + the
        // command-trace shim into the agent process AT SPAWN TIME. That is only
        // possible for instances that OWN the spawn (constructed via
        // [`PtyRunningAgent::spawn`]), which injected the redirect already. For
        // those we record the (matching) redirect so callers/tests can confirm
        // what is active; the child env is immutable post-fork, so this cannot
        // re-route an already-running child to a DIFFERENT target.
        //
        // For `new`-wrapped instances (which only hold a byte writer into an
        // already-spawned agent's PTY) there is no spawn to inject into, so this
        // honestly returns `NotSupported` — matching `command_redirect: false`
        // in that instance's capabilities.
        if !self.command_redirect_capable {
            return Err(RunningAgentError::not_supported(
                "PtyRunningAgent: command redirect requires an adapter-owned PTY spawn \
                 (construct via PtyRunningAgent::spawn)",
            ));
        }
        let guard = self.active_redirect.lock().await;
        if *guard == redirect {
            return Ok(());
        }
        // The spawn already baked its redirect env into the child; a native TUI
        // cannot be re-pointed mid-flight without re-spawning.
        Err(RunningAgentError::not_supported(
            "PtyRunningAgent: redirect is injected at spawn time and cannot change for a \
             running child (re-spawn to change targets)",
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
        // If this instance owns a spawn, don't leak the child/PTY-reader when
        // dropped without an explicit `stop`/`wait_for_exit`.
        if let Ok(mut guard) = self.child.try_lock() {
            if let Some(mut spawned) = guard.take() {
                if let Some(task) = spawned.reader_task.take() {
                    task.abort();
                }
                let _ = spawned.child.kill();
                // Reap to avoid a zombie; ignore the result.
                let _ = spawned.child.wait();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use ah_process_output::ReliableOutput;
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    async fn acp_request_rejected() {
        let (agent, _reader) = make_agent("pty-3");
        let err = agent
            .send_input(AgentInput::AcpRequest(serde_json::Value::Null))
            .await
            .expect_err("must reject");
        assert!(matches!(err, RunningAgentError::NotSupported(_)));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn set_model_and_permissions_are_not_supported() {
        let (agent, _reader) = make_agent("pty-4");
        let err = agent.set_model("claude-3.5").await.expect_err("must reject");
        assert!(matches!(err, RunningAgentError::NotSupported(_)));
        let err = agent.respond_to_permission("req-1", true).await.expect_err("must reject");
        assert!(matches!(err, RunningAgentError::NotSupported(_)));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn output_buffer_is_bounded_and_observable() {
        let (agent, _reader) = make_agent("pty-5");
        agent.feed_output(b"hello").await;
        agent.feed_output(b" world").await;
        let snapshot = agent.current_buffer().await;
        assert_eq!(snapshot.as_slice(), b"hello world");
    }

    /// EP16: a subscriber sees every chunk fed after it subscribed, in order,
    /// which the rolling snapshot cannot promise.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn output_subscribers_see_the_stream_from_subscription() {
        let (agent, _reader) = make_agent("pty-5b");
        agent.feed_output(b"before").await;
        let mut output = agent.subscribe_output();
        agent.feed_output(b"one").await;
        agent.feed_output(b"two").await;
        assert_eq!(output.recv().await.unwrap(), b"one");
        assert_eq!(output.recv().await.unwrap(), b"two");
        assert!(output.try_recv().is_err());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn new_instance_rejects_redirect_and_reports_incapable() {
        // A `new`-wrapped adapter does not own a spawn, so it cannot inject a
        // redirect env — it must advertise `command_redirect: false` and reject
        // `set_command_redirect`.
        let (agent, _reader) = make_agent("pty-noredirect");
        assert!(!agent.capabilities().command_redirect);
        let err = agent
            .set_command_redirect(CommandRedirect::Remote {
                command_exec_socket: std::path::PathBuf::from("/tmp/does-not-matter.sock"),
                exec_nonce: None,
            })
            .await
            .expect_err("new-wrapped instance must reject redirect");
        assert!(matches!(err, RunningAgentError::NotSupported(_)));
        assert_eq!(agent.active_redirect().await, CommandRedirect::Local);
    }

    /// Write a stand-in for the command-trace shim into `dir` and return its path.
    ///
    /// The file is really handed to the dynamic loader of the spawned `/bin/sh`,
    /// so it must be something the loader tolerates:
    ///
    /// * glibc's `ld.so` reports an unloadable `LD_PRELOAD` entry and carries on
    ///   ("cannot be preloaded ... ignored"), so a few junk bytes suffice on
    ///   Linux and keep the test free of any build dependency.
    /// * macOS `dyld` instead ABORTS the process ("terminating because inserted
    ///   dylib ... could not be loaded"), which `wait_for_exit` reports as `-1`.
    ///   SIP normally hides this by scrubbing `DYLD_*` from protected binaries
    ///   such as `/bin/sh`, but on a host with SIP disabled the variable
    ///   survives and a junk file kills the "agent" before it runs. So on macOS
    ///   the stand-in is a copy of a small, dependency-free system dylib
    ///   (only `libSystem`) whose initialisers do nothing observable, which
    ///   `dyld` loads cleanly whether or not SIP is enabled.
    ///   See dyld(1) for `DYLD_INSERT_LIBRARIES` and
    ///   <https://developer.apple.com/library/archive/documentation/Security/Conceptual/System_Integrity_Protection_Guide/RuntimeProtections/RuntimeProtections.html>
    ///   for SIP's scrubbing of `DYLD_*` variables.
    #[cfg(unix)]
    fn write_stand_in_shim(dir: &std::path::Path) -> PathBuf {
        if cfg!(target_os = "macos") {
            // Both trampoline dylibs have shipped in /usr/lib (outside the
            // dyld shared cache) on every supported macOS release.
            const CANDIDATES: &[&str] = &[
                "/usr/lib/libobjc-trampolines.dylib",
                "/usr/lib/libffi-trampolines.dylib",
            ];
            let source = CANDIDATES
                .iter()
                .map(std::path::Path::new)
                .find(|path| path.is_file())
                .unwrap_or_else(|| {
                    panic!(
                        "no loadable stand-in dylib found among {CANDIDATES:?}; this test \
                         needs one to stand in for the command-trace shim under dyld"
                    )
                });
            let shim = dir.join("libah_command_trace_shim.dylib");
            std::fs::copy(source, &shim).expect("copy stand-in shim dylib");
            shim
        } else {
            let shim = dir.join("libah_command_trace_shim.so");
            std::fs::write(&shim, b"\x7fELF fake shim").expect("write shim");
            shim
        }
    }

    /// Whether the preload variable `native_preload_var()` survives into a
    /// child `/bin/sh`, probed directly with `std::process::Command` (no PTY).
    ///
    /// On Linux it always survives. On macOS, dyld removes every `DYLD_*`
    /// variable from "restricted" processes, which with System Integrity
    /// Protection enabled includes Apple-signed binaries such as `/bin/sh`;
    /// with SIP disabled the variable survives. Probing the actual behaviour
    /// (rather than parsing `csrutil status`, which also reports custom
    /// configurations) tells the test exactly whether an empty `PRELOAD=` in
    /// the agent's report is the platform scrubbing the variable or a product
    /// regression that failed to inject it. `shim` must be loadable (see
    /// [`write_stand_in_shim`]), because when the variable survives dyld really
    /// inserts it into the probe shell.
    #[cfg(unix)]
    fn preload_var_reaches_protected_shell(shim: &std::path::Path) -> bool {
        let var = native_preload_var();
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("printf '%s' \"${var}\""))
            .env(var, shim)
            .reliable_output()
            .expect("run /bin/sh preload probe");
        assert!(
            output.status.success(),
            "/bin/sh preload probe failed ({}); stderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        !output.stdout.is_empty()
    }

    /// The core NATIVE-path proof: a spawn-owning `PtyRunningAgent` injects the
    /// command-trace shim `LD_PRELOAD` + `AH_REMOTE_COMMAND_EXEC_SOCKET` (from
    /// `CommandRedirect::agent_env()`) into the agent process at spawn time.
    ///
    /// We spawn a `/bin/sh` "agent" that self-reports the two env vars it was
    /// launched with into a temp file, then assert both are present — i.e. the
    /// redirect was genuinely injected at the spawn seam.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn spawn_injects_shim_and_redirect_env() {
        use ah_running_agent::RunningAgent;

        let dir = tempfile::tempdir().expect("tempdir");
        // A stand-in shim file: the explicit `AH_CMDTRACE_SHIM_PATH` override
        // only checks `is_file()`, so the path resolves deterministically in CI.
        let shim = write_stand_in_shim(dir.path());
        // The (already-forwarded) command-exec socket the redirect targets.
        let sock = dir.path().join("cmd-exec.sock");
        let out = dir.path().join("agent-env.out");

        // The "agent": echo the two env vars the shim/redirect must have set,
        // then exit. This mirrors a native TUI's self-exec launch inheriting
        // the injected env.
        let script = format!(
            "printf 'PRELOAD=%s\\nSOCK=%s\\nPASS=%s\\n' \
             \"$LD_PRELOAD$DYLD_INSERT_LIBRARIES\" \
             \"$AH_REMOTE_COMMAND_EXEC_SOCKET\" \
             \"$AH_CMDTRACE_PASSTHROUGH\" > {}",
            out.display()
        );

        // Scope the env override so it does not leak to other tests.
        // SAFETY: single-threaded test setup section.
        unsafe {
            std::env::set_var("AH_CMDTRACE_SHIM_PATH", &shim);
        }

        let redirect = CommandRedirect::Remote {
            command_exec_socket: sock.clone(),
            exec_nonce: None,
        };
        let injected_env = command_redirect_agent_env(&redirect, "");
        assert!(
            injected_env.iter().any(|(key, value)| key == native_preload_var()
                && value.split(':').any(|entry| entry == shim.to_string_lossy())),
            "spawn env must include the command-trace shim in {}; got {injected_env:?}",
            native_preload_var()
        );
        let agent = PtyRunningAgent::spawn(
            "pty-spawn",
            "/bin/sh",
            &["-c".to_string(), script],
            &[],
            redirect.clone(),
        )
        .expect("spawn PTY agent");

        // The spawn-owning instance advertises the capability and records the
        // redirect it was launched with.
        assert!(agent.capabilities().command_redirect);
        assert_eq!(agent.active_redirect().await, redirect);

        // Let the "agent" run to completion and reap it.
        let code = tokio::time::timeout(Duration::from_secs(10), agent.wait_for_exit())
            .await
            .expect("agent exited in time")
            .expect("exit code");
        assert_eq!(code, 0, "sh agent should exit cleanly");

        unsafe {
            std::env::remove_var("AH_CMDTRACE_SHIM_PATH");
        }

        let contents = std::fs::read_to_string(&out).expect("agent wrote env file");
        // On macOS with System Integrity Protection enabled, protected system
        // binaries such as `/bin/sh` have DYLD_INSERT_LIBRARIES scrubbed before
        // the script can print it, so an empty value is the expected outcome
        // there; the direct `command_redirect_agent_env` assertion above
        // verifies the spawn contract. Whether the platform scrubs is probed,
        // not assumed: wherever the variable reaches `/bin/sh` (Linux, or
        // macOS with SIP disabled) the child's preload must name the shim, so
        // a product regression that drops the injection fails here.
        let preload_line = contents
            .lines()
            .find_map(|line| line.strip_prefix("PRELOAD="))
            .unwrap_or_else(|| panic!("agent env file lacks a PRELOAD line; got:\n{contents}"));
        if preload_var_reaches_protected_shell(&shim) {
            assert!(
                preload_line.split(':').any(|entry| entry == shim.to_string_lossy()),
                "child preload must carry the command-trace shim; got:\n{contents}"
            );
        } else {
            // Semantically `assert!(cfg!(target_os = "macos"), ..)`, written as
            // an `if` because the macro argument const-folds to `false` off
            // macOS and `clippy::assertions_on_constants` rejects it under
            // `-D warnings`. Behaviour is identical: reaching this branch is a
            // failure everywhere except macOS, where dyld is what removes the
            // variable.
            if !cfg!(target_os = "macos") {
                panic!("only macOS dyld scrubs the preload variable from /bin/sh");
            }
        }
        // The redirect's command-exec socket reached the child.
        assert!(
            contents.contains(&*sock.to_string_lossy()),
            "child must carry AH_REMOTE_COMMAND_EXEC_SOCKET from the redirect; got:\n{contents}"
        );
        // The passthrough marker the shim's rewrite hook consults is set.
        assert!(
            contents.contains("PASS=1"),
            "child must carry AH_CMDTRACE_PASSTHROUGH=1; got:\n{contents}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn spawn_stop_kills_owned_child() {
        use ah_running_agent::RunningAgent;

        // A long-running "agent" the adapter must be able to kill via `stop`.
        let agent = PtyRunningAgent::spawn(
            "pty-stop",
            "/bin/sh",
            &["-c".to_string(), "sleep 30".to_string()],
            &[],
            CommandRedirect::Local,
        )
        .expect("spawn");
        assert!(agent.is_running().await);
        // A spawn-owning instance advertises the redirect capability regardless
        // of the (possibly Local) target it was launched with.
        assert!(agent.capabilities().command_redirect);
        agent.stop().await.expect("stop");
        assert!(!agent.is_running().await);
    }

    /// Regression: keystrokes written while the agent is printing must neither
    /// be lost nor lose output. Reading and writing went through ONE
    /// `tokio::fs::File` (a `tokio::io::split` of the master), and that type
    /// discards an in-flight read's data (and tries to seek, which a PTY
    /// refuses) when a write lands on it, so a TUI driven while it redraws
    /// could drop keystrokes and freeze its output — found driving Gemini CLI
    /// char by char for EP16.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[serial_test::parallel(env)]
    async fn interleaved_input_and_output_lose_nothing() {
        use ah_running_agent::RunningAgent;
        // Echo every line back, while also printing continuously so reads are
        // always in flight when keystrokes are written.
        let agent = PtyRunningAgent::spawn(
            "pty-interleave",
            "/bin/sh",
            &[
                "-c".to_string(),
                "stty -echo; (while :; do echo noise; sleep 0.002; done) & \
                 while IFS= read -r l; do echo \"got:$l\"; done"
                    .to_string(),
            ],
            &[],
            CommandRedirect::Local,
        )
        .expect("spawn");
        let mut output = agent.subscribe_output();
        const LINES: usize = 60;
        let reader = tokio::spawn(async move {
            let mut seen = String::new();
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
            loop {
                if (0..LINES).all(|n| seen.contains(&format!("got:line-{n}-end"))) {
                    return Ok(seen);
                }
                match tokio::time::timeout_at(deadline, output.recv()).await {
                    Ok(Ok(chunk)) => seen.push_str(&String::from_utf8_lossy(&chunk)),
                    Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                    _ => return Err(seen),
                }
            }
        });
        for n in 0..LINES {
            for byte in format!("line-{n}-end\r").bytes() {
                tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    agent.send_input(AgentInput::Keystrokes(vec![byte])),
                )
                .await
                .expect("a keystroke write stalled")
                .expect("write");
            }
        }
        let result = reader.await.expect("reader task");
        agent.stop().await.expect("stop");
        if let Err(seen) = result {
            let missing: Vec<usize> =
                (0..LINES).filter(|n| !seen.contains(&format!("got:line-{n}-end"))).collect();
            panic!("lines lost through the PTY: {missing:?}");
        }
    }

    /// `spawn_in` starts the agent in the given directory, and its output
    /// reaches a subscriber.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn spawn_in_runs_the_agent_in_its_working_dir() {
        use ah_running_agent::RunningAgent;
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dunce::canonicalize(dir.path()).expect("canonical dir");
        let agent = PtyRunningAgent::spawn_in(
            "pty-cwd",
            "/bin/sh",
            &["-c".to_string(), "pwd -P; sleep 30".to_string()],
            &[],
            CommandRedirect::Local,
            Some(&dir),
        )
        .expect("spawn");
        let mut output = agent.subscribe_output();
        let mut seen = String::from_utf8_lossy(&agent.current_buffer().await).into_owned();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while !seen.contains(&dir.display().to_string()) {
            let chunk = tokio::time::timeout_at(deadline, output.recv())
                .await
                .unwrap_or_else(|_| panic!("no pwd output; saw {seen:?}"))
                .expect("output");
            seen.push_str(&String::from_utf8_lossy(&chunk));
        }
        agent.stop().await.expect("stop");
    }

    // --- SBI-M4b sibling: AgentHarborFS static-binary LEAK guard ------------------

    /// A DYNAMIC agent (this test binary HAS a PT_INTERP) with an agentharborfs
    /// interpose preload set → the guard returns `None` (byte-identical: the
    /// no-op-vs-real distinction only matters for LD_PRELOAD-immune agents).
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn agentharborfs_guard_dynamic_agent_is_unchanged() {
        let self_exe = std::env::current_exe().expect("current exe");
        // Sanity: the test runner IS dynamically linked (has PT_INTERP).
        assert!(
            !ah_static_inject::is_ld_preload_immune_resolving_wrappers(&self_exe),
            "test binary unexpectedly LD_PRELOAD-immune; cannot assert dynamic path"
        );
        let extra_env = vec![
            (
                native_preload_var().to_string(),
                "/lib/libagentharborfs_interpose_shim.so".to_string(),
            ),
            (
                "AGENTHARBORFS_INTERPOSE_SOCKET".to_string(),
                "/tmp/fs.sock".to_string(),
            ),
            (
                "AGENTHARBORFS_INTERPOSE_REMOTE".to_string(),
                "1".to_string(),
            ),
        ];
        let guard = agentharborfs_static_preload_guard(self_exe.as_os_str(), &extra_env);
        assert!(
            guard.is_none(),
            "dynamic agent must NOT be guarded (byte-identical agentharborfs path)"
        );
    }

    /// Dropping the agentharborfs shim from an inherited preload keeps every other
    /// library, in its order, and leaves nothing behind when the shim was all.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn without_agentharborfs_shim_keeps_other_preloads() {
        assert_eq!(
            without_agentharborfs_shim(
                "/usr/lib/libfoo.so:/lib/libagentharborfs_interpose_shim.so:/opt/libbar.so"
            ),
            "/usr/lib/libfoo.so:/opt/libbar.so"
        );
        assert_eq!(
            without_agentharborfs_shim("/lib/LibAgentHarborFS_Interpose_Shim.dylib"),
            ""
        );
        assert_eq!(without_agentharborfs_shim(""), "");
        assert_eq!(
            without_agentharborfs_shim("::/usr/lib/libfoo.so:"),
            "/usr/lib/libfoo.so"
        );
    }

    /// No agentharborfs preload configured for the agent → nothing to guard, even if
    /// the target were static. Returns `None`.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn agentharborfs_guard_absent_when_no_interpose_env() {
        let self_exe = std::env::current_exe().expect("current exe");
        // Command-trace-only env (no AGENTHARBORFS_INTERPOSE_SOCKET) → no guard.
        let extra_env = vec![(
            "AH_REMOTE_COMMAND_EXEC_SOCKET".to_string(),
            "/tmp/cmd.sock".to_string(),
        )];
        assert!(
            agentharborfs_static_preload_guard(self_exe.as_os_str(), &extra_env).is_none(),
            "no agentharborfs interpose env → no guard"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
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

    /// Stopping the adapter (or replacing its watcher) aborts the task that
    /// forwards the attached watcher's events, which drops the watcher without
    /// stopping it. The watcher's own polling task must end with it: before
    /// watchers stopped their task on drop, it kept polling the session file
    /// for as long as the process lived. Observed through the runtime's count
    /// of live tasks, which returns to what it was before the attach.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn stopping_the_adapter_ends_the_attached_watchers_task() {
        let metrics = tokio::runtime::Handle::current().metrics();
        let dir = tempfile::TempDir::new().expect("temp dir");
        let session = dir.path().join("session.jsonl");
        std::fs::write(&session, "").expect("write session file");
        let (agent, _reader) = make_agent("pty-watcher-drop");
        let before = metrics.num_alive_tasks();

        agent
            .attach_watcher(
                Box::new(crate::session_watchers::ClaudeCodeSessionWatcher::new(
                    session,
                )),
                false,
            )
            .await
            .expect("attach watcher");
        // The watch loop and the forwarder.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(metrics.num_alive_tasks(), before + 2);

        agent.stop().await.expect("stop");
        tokio::time::timeout(Duration::from_secs(60), async {
            while metrics.num_alive_tasks() > before {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the watcher's polling task outlived the adapter's stop");
    }
}
