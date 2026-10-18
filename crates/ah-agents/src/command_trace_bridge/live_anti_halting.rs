// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Anti-Halting Monitor on **live** command execution
//! (`specs/Agent-Anti-Halting.md`; Agent Notification Channel M10).
//!
//! A [`CommandTraceBridge`](super::CommandTraceBridge) started with a
//! [`LiveAntiHaltingSetup`] hands every command-trace request the shim reports
//! to a [`LiveAntiHalting`] task, which runs one [`AntiHaltingMonitor`] per
//! **command** the agent runs and acts on what the monitors conclude:
//!
//! ```text
//! shim ─► CommandTraceServer ─► bridge handler ─► LiveInput ─► LiveCommands task
//!                                                               │  one AntiHaltingMonitor per command
//!                                                               │  (shared HangDiagnosticEngine)
//!                         BroadcastEventEmitter ◄───────────────┘
//!                          ├─ LadderEventForwarder ─► AntiHaltingChannel::run ─► session queue
//!                          └─ ConclusionTap ─► StallIncident ─► AntiHaltingResumeConfirmed
//! ```
//!
//! ## What a command is
//!
//! The shim reports **every** traced process, and an agent's process tree holds
//! much that is not a command it is waiting on: the agent itself, the
//! launcher plumbing that starts it, language servers and MCP servers that
//! idle by design for the whole session. Monitoring those would conclude a
//! stall for every one of them. A **command** is what an agent runs a tool
//! command as — a **shell invoked on a command string** (`bash -c …`,
//! `zsh -lc …`, `sh -c …`, `cmd /c …`, `pwsh -Command …`, also behind a
//! wrapper such as `sandbox-exec … -- bash -lc …`; the command-string flag
//! must be among the shell's *leading* options, [`invokes_shell_command`]) —
//! **started by the agent**, and not inside an already-monitored command's
//! tree.
//!
//! "Started by the agent" is decided from **agent-side** processes — the
//! agent's own runtime and the plumbing that launches it — which are never
//! commands:
//!
//! * the **recorded command**: started by the process hosting the recording
//!   ([`LiveAntiHaltingSetup::with_agent_host`], the recorder), or by the
//!   command supervisor that process started to own it
//!   (`ah_proc_contain::command_supervisor`);
//! * a process an Agent Harbor launcher **marked** as the agent or its launch
//!   wrapper (`ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV`, naming the
//!   marked process's parent: `ah <agent> --no-record`, the `sh -c` stdin-prompt
//!   wrappers, the request-capture launcher and every ACP launch set it on the
//!   process they start). Everything between such a process and the recorder
//!   launches the agent too: it becomes agent-side, and a command-string shell
//!   among it that was taken for a command is released;
//! * **everything an agent-side process starts that is not a command-string
//!   shell**: the agent's runtime, however it is shaped — a relaunch of itself
//!   (Gemini CLI's heap-sized child), the native binary its npm wrapper starts
//!   (Codex from npm), a launcher's child (Qwen Code's `cli-entry.js`), a
//!   child of the same image, a forked child before it executes (re-judged
//!   when it executes a command string), and the helpers it runs (language
//!   servers, MCP servers started directly). There is no reliable sign, when
//!   such a process starts, of whether it is the agent's runtime or a helper,
//!   and the two mistakes are not alike: taking a runtime for a helper loses
//!   every command the agent runs; taking a helper for the runtime only makes
//!   the shells the helper starts commands, and those are told apart below.
//!
//! A process the reports leave unplaced — its own start not reported yet
//! (each process reports on its own connection), or never (an untraced image,
//! such as `/usr/bin/env`, between traced ones) — is placed by walking up its
//! ancestry with the inspector to a placed process and judging each ancestor
//! on the way down as if its start had been reported.
//!
//! Not every shell the agent starts is a command it waits on. The agent's
//! **internal shells** ([`agent_internal_shell`]) — Agent Harbor's own hooks,
//! the hooks the agents mark as such, Claude Code's harness shells (its
//! `AI_AGENT=…_harness` tag, which its Bash tool replaces with `…_agent`), the
//! shell-environment snapshots and probes of Claude Code, Codex, Goose and
//! Grok — and everything they run are not monitored. A **package runner's
//! script** ([`is_package_script`]: npm/`npx` starting a package's program
//! through `sh -c`) is launch plumbing, like the launch wrappers: not a
//! command, and the program it starts — the agent itself under
//! `npx @google/gemini-cli`, or a helper such as an `npx`-launched MCP
//! server — is agent-side like any other. The shells a helper starts (an MCP
//! server running a tool) are commands: the agent waits on that tool call
//! just as on its own commands, and nothing at a helper's start tells it from
//! the agent's own runtime. A command that turns out to speak JSON-RPC on
//! its standard output — a stdio MCP or language server the agent launched
//! through a shell — is released as soon as its first message shows it
//! ([`speaks_protocol`]), long before any deadline, and so is a command that
//! runs Agent Harbor's own `ah agent monitor`, which idles by design. Without
//! a configured agent host (a synthetic feed) every command-string shell
//! outside a monitored tree is a command.
//!
//! Every traced process started under a monitored command joins its tree, so
//! its output is the command's output; the diagnosis looks at the whole tree
//! regardless (the engine walks the process tree itself). A command whose
//! reported parent is not its parent on this host — the pids of a PID
//! namespace (`sandbox-core` on Linux) — is not monitored: it could not be
//! inspected.
//!
//! Commands run concurrently: each has its own monitor, keyed by the
//! command-trace id the shim names its process by
//! (`ah_command_trace_proto::command_id_for_pid`), with at most
//! [`DEFAULT_MAX_LIVE_COMMANDS`] at once. A command stops being monitored at
//! its `CommandEnd` — reported by the process's own exit hook and by its
//! parent's `wait` hook (which is the only report when the command's image
//! does not load the shim: a system shell on a SIP-enabled Mac) — or, on
//! Windows, where the shim reports no end, when a check finds the process
//! exited (with its exit code, through a process handle opened at its start).
//! A process killed by a signal under an untraced parent reports no end at
//! all, so a check that finds the process gone (or its pid recycled) ends it
//! after a grace period. Session end stops every monitor.
//!
//! ## What a live monitor does at a conclusion
//!
//! It **notifies**: the conclusion is published as one class-1
//! `stall.concluded` on the session's queue, and the command's end retracts
//! it. The monitor's [`HangAction::Kill`] recommendation is not acted on —
//! `specs/Agent-Anti-Halting.md` § "Mitigation Actions" terminates a stuck tree
//! only "when termination is configured", and the configurable delivery
//! (`[anti_halting.process_timeouts]`: backoff reminders, auto-backgrounding)
//! plugs in through each conclusion's `StallDelivery`, which a live monitor
//! leaves at `Monitor`.
//!
//! ## Recovery: `StallIncident` → `AntiHaltingResumeConfirmed`
//!
//! Each conclusion opens a [`StallIncident`] for the session. The incident is
//! confirmed — one `AntiHaltingResumeConfirmed` session event, the one the
//! prevented-halts metric counts — by the first qualifying recovery action
//! ([`StallIncident::try_confirm`]) attributable to it: the **stalled command
//! itself** ending with exit code 0, a command the agent **started after the
//! conclusion** ending with exit code 0, or a file written. A command that was
//! already running when the stall was concluded finishing normally is not the
//! intervention working, and processes that are not monitored commands (the
//! agent's own helpers) never count.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use ah_command_trace_proto::{Request, UNATTRIBUTED_COMMAND_ID};
use ah_command_trace_server::anti_halting::{
    AntiHaltingConfig, AntiHaltingEvent, AntiHaltingMonitor, BroadcastEventEmitter, EventEmitter,
    HangAction, LadderEventForwarder, RecoveryAction, StallIncident,
};
use ah_hang_diag::{HangDiagnosticEngine, StallConclusion};
use ah_notification_routing::AntiHaltingChannel;
use ah_proc_inspect::{InspectError, ProcessState};
use ah_rest_api_contract::SessionEvent as RecordedSessionEvent;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

/// The most commands monitored at once in one session. Agents run a handful
/// concurrently; the bound keeps a runaway fan-out from turning into as many
/// monitors (and diagnoses).
pub const DEFAULT_MAX_LIVE_COMMANDS: usize = 64;

/// The most command output queued between the shim's connections and the
/// monitor task. Output is a progress signal and the output guard's input,
/// never worth blocking a traced process's `write()` for; past this, chunks
/// are dropped (and the drop is logged once).
const MAX_QUEUED_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

/// The most processes tracked as members of one command's tree.
const MAX_TREE_MEMBERS: usize = 4096;

/// The most parent links remembered from `CommandStart`s (a cache in front of
/// inspecting the process).
const MAX_REMEMBERED_PARENTS: usize = 4096;

/// The most stall incidents open (concluded, not yet confirmed) at once.
const MAX_OPEN_INCIDENTS: usize = 64;

/// The longest command description handed to a monitor.
const MAX_COMMAND_DESCRIPTION: usize = 4096;

/// How long session end waits for the class-1 producer to act on the last
/// ladder events (the retractions of standing conclusions).
const CHANNEL_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a command whose process is gone waits for its `CommandEnd` before
/// it is ended without one. A process's own exit hook sends the end just
/// before the process dies, on another connection the bridge reads
/// concurrently; ending the command at the first check that finds it gone
/// would race that message and lose the exit status.
const GONE_GRACE: Duration = Duration::from_secs(1);

/// The most processes remembered as agent-side (the agent and its launch
/// plumbing, and what agent-side shells run): a handful per session.
const MAX_AGENT_SIDE: usize = 4096;

/// How far up from a marked agent the launch chain is followed to the agent
/// host.
const MAX_LAUNCH_HOPS: usize = 64;

/// The most standard-output bytes held while deciding whether a command
/// speaks a protocol ([`speaks_protocol`]): its first line.
const MAX_PROTOCOL_PROBE_BYTES: usize = 64 * 1024;

/// `CommandChunk::stream_type` of standard output.
const STDOUT_STREAM: u8 = 0;

/// The argument the recorder's command supervisor is re-executed with
/// (`ah_proc_contain::command_supervisor::ARGUMENT`): the supervisor stands
/// between the recorder and the recorded command on Unix.
#[cfg(unix)]
const COMMAND_SUPERVISOR_ARGUMENT: Option<&str> =
    Some(ah_proc_contain::command_supervisor::ARGUMENT);
#[cfg(not(unix))]
const COMMAND_SUPERVISOR_ARGUMENT: Option<&str> = None;

/// Shells whose command-string invocation is the unit a live monitor watches.
const SHELLS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "mksh",
    "ash",
    "fish",
    "pwsh",
    "powershell",
    "cmd",
];

/// Everything a bridge needs to monitor a session's live commands.
///
/// The configuration is resolved by whoever owns the session — the recorder
/// (`ah agent record`), with the session's identity, organization and daemon
/// database resolved the way `ah agent monitor` resolves them — and handed to
/// [`CommandTraceBridgeConfig::anti_halting`](super::CommandTraceBridgeConfig::anti_halting).
#[derive(Clone)]
pub struct LiveAntiHaltingSetup {
    config: AntiHaltingConfig,
    session_id: String,
    channel: Option<AntiHaltingChannel>,
    session_events: Option<mpsc::UnboundedSender<RecordedSessionEvent>>,
    agent_host_pid: Option<u32>,
    engine: Option<Arc<HangDiagnosticEngine>>,
    max_commands: usize,
}

impl std::fmt::Debug for LiveAntiHaltingSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveAntiHaltingSetup")
            .field("config", &self.config)
            .field("session_id", &self.session_id)
            .field("channel", &self.channel.is_some())
            .field("session_events", &self.session_events.is_some())
            .field("agent_host_pid", &self.agent_host_pid)
            .field(
                "engine",
                &self.engine.as_ref().map(|engine| engine.platform()),
            )
            .field("max_commands", &self.max_commands)
            .finish()
    }
}

impl LiveAntiHaltingSetup {
    /// Monitor `session_id`'s commands under `config`.
    #[must_use]
    pub fn new(config: AntiHaltingConfig, session_id: impl Into<String>) -> Self {
        Self {
            config,
            session_id: session_id.into(),
            channel: None,
            session_events: None,
            agent_host_pid: None,
            engine: None,
            max_commands: DEFAULT_MAX_LIVE_COMMANDS,
        }
    }

    /// Publish conclusions through `channel` (M7's class-1 producer, built for
    /// this session). Without one, a conclusion is still persisted and logged
    /// but reaches no queue.
    #[must_use]
    pub fn with_channel(mut self, channel: AntiHaltingChannel) -> Self {
        self.channel = Some(channel);
        self
    }

    /// Send the session events a live monitor produces
    /// (`AntiHaltingResumeConfirmed`) to `events`, where the owner records
    /// them with the session.
    #[must_use]
    pub fn with_session_events(
        mut self,
        events: mpsc::UnboundedSender<RecordedSessionEvent>,
    ) -> Self {
        self.session_events = Some(events);
        self
    }

    /// The process hosting the agent — the recorder. A shell that is the
    /// recorded command (started by it, or by the command supervisor it
    /// started) is the agent, not a command.
    #[must_use]
    pub fn with_agent_host(mut self, pid: u32) -> Self {
        self.agent_host_pid = Some(pid);
        self
    }

    /// Diagnose with `engine` instead of the platform's.
    #[must_use]
    pub fn with_engine(mut self, engine: Arc<HangDiagnosticEngine>) -> Self {
        self.engine = Some(engine);
        self
    }

    /// Monitor at most `max` commands at once.
    #[must_use]
    pub fn with_max_commands(mut self, max: usize) -> Self {
        self.max_commands = max.max(1);
        self
    }

    /// The monitor configuration.
    #[must_use]
    pub fn config(&self) -> &AntiHaltingConfig {
        &self.config
    }

    /// The monitored session.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Whether conclusions reach a queue.
    #[must_use]
    pub fn has_channel(&self) -> bool {
        self.channel.is_some()
    }
}

/// One command-trace observation, as the monitor task consumes it.
#[derive(Debug)]
enum LiveInput {
    Start {
        command_id: u64,
        pid: u32,
        ppid: u32,
        executable: String,
        args: Vec<String>,
        /// What its environment says about it.
        marks: StartMarks,
    },
    Output {
        command_id: u64,
        stream: u8,
        data: Vec<u8>,
    },
    End {
        command_id: u64,
        exit_code: Option<i32>,
        signal: Option<i32>,
    },
    FileWrite {
        command_id: u64,
        path: String,
        bytes_written: u64,
    },
    Shutdown(Option<oneshot::Sender<()>>),
}

/// The non-blocking side of a [`LiveAntiHalting`] task: what the bridge's
/// request handler (and any other source of command observations) feeds.
#[derive(Clone)]
pub struct LiveAntiHaltingInput {
    sender: mpsc::UnboundedSender<LiveInput>,
    queued_output: Arc<AtomicUsize>,
    output_dropped: Arc<AtomicBool>,
}

impl LiveAntiHaltingInput {
    /// Hand one command-trace request to the monitors. Never blocks: the
    /// shim's connection is waiting on the handler, and a traced process's
    /// `write()` on the shim.
    pub fn observe(&self, request: &Request) {
        let input = match request {
            Request::CommandStart(start) => LiveInput::Start {
                command_id: start.command_id,
                pid: start.pid,
                ppid: start.ppid,
                executable: String::from_utf8_lossy(&start.executable).into_owned(),
                args: start
                    .args
                    .iter()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .collect(),
                marks: StartMarks::read(&start.args, &start.env, start.ppid),
            },
            Request::CommandChunk(chunk) => {
                let len = chunk.data.len();
                let queued = self.queued_output.fetch_add(len, Ordering::Relaxed);
                if queued.saturating_add(len) > MAX_QUEUED_OUTPUT_BYTES {
                    self.queued_output.fetch_sub(len, Ordering::Relaxed);
                    if !self.output_dropped.swap(true, Ordering::Relaxed) {
                        warn!(
                            component = "ah-agents",
                            operation = "live_anti_halting",
                            queued_bytes = queued,
                            "the anti-halting monitor is behind on command output; dropping \
                             chunks until it catches up (output is a progress signal only)"
                        );
                    }
                    return;
                }
                LiveInput::Output {
                    command_id: chunk.command_id,
                    stream: chunk.stream_type,
                    data: chunk.data.clone(),
                }
            }
            Request::CommandEnd(end) => {
                let (exit_code, signal) = super::end_status(end);
                LiveInput::End {
                    command_id: end.command_id,
                    exit_code,
                    signal,
                }
            }
            Request::FileWrite(write) => LiveInput::FileWrite {
                command_id: write.command_id,
                path: String::from_utf8_lossy(&write.path).into_owned(),
                bytes_written: write.bytes_written,
            },
            Request::Handshake(_)
            | Request::AllowlistInsert(_)
            | Request::AllowlistMatchConsume(_) => {
                return;
            }
        };
        // The task is gone only after shutdown; nothing is left to tell.
        let _ = self.sender.send(input);
    }

    /// Report a file written in the session by a source other than the shim
    /// (the recorder's native session watcher sees the agent's own edits),
    /// attributed to no particular command.
    pub fn record_file_write(&self, path: impl Into<String>, bytes_written: u64) {
        let _ = self.sender.send(LiveInput::FileWrite {
            command_id: UNATTRIBUTED_COMMAND_ID,
            path: path.into(),
            bytes_written,
        });
    }
}

/// The running monitor task for one session's live commands.
pub struct LiveAntiHalting {
    input: LiveAntiHaltingInput,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl LiveAntiHalting {
    /// Start monitoring per `setup`, or `None` when the configuration
    /// disables the monitor (`[anti_halting] enabled = false`).
    ///
    /// Must be called inside a tokio runtime.
    #[must_use]
    pub fn start(setup: LiveAntiHaltingSetup) -> Option<Self> {
        if !setup.config.enabled {
            debug!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id = %setup.session_id,
                "[anti_halting] enabled = false; not monitoring live commands"
            );
            return None;
        }
        let (sender, receiver) = mpsc::unbounded_channel();
        let queued_output = Arc::new(AtomicUsize::new(0));
        let input = LiveAntiHaltingInput {
            sender,
            queued_output: Arc::clone(&queued_output),
            output_dropped: Arc::new(AtomicBool::new(false)),
        };
        let commands = LiveCommands::new(setup, queued_output);
        let task = tokio::spawn(commands.run(receiver));
        Some(Self {
            input,
            task: Some(task),
        })
    }

    /// The input side, for the bridge's request handler.
    #[must_use]
    pub fn input(&self) -> LiveAntiHaltingInput {
        self.input.clone()
    }

    /// See [`LiveAntiHaltingInput::record_file_write`].
    pub fn record_file_write(&self, path: impl Into<String>, bytes_written: u64) {
        self.input.record_file_write(path, bytes_written);
    }

    /// Stop every monitor — retracting each standing conclusion — and wait
    /// for the class-1 producer to act on it.
    pub async fn shutdown(mut self) {
        let (done, finished) = oneshot::channel();
        if self.input.sender.send(LiveInput::Shutdown(Some(done))).is_ok() {
            let _ = tokio::time::timeout(CHANNEL_DRAIN_TIMEOUT * 2, finished).await;
        }
        if let Some(task) = self.task.take() {
            let _ = tokio::time::timeout(CHANNEL_DRAIN_TIMEOUT, task).await;
        }
    }
}

impl Drop for LiveAntiHalting {
    fn drop(&mut self) {
        // Not awaited: the task stops its monitors on its own. An owner that
        // must see the retractions land calls `shutdown`.
        if self.task.is_some() {
            let _ = self.input.sender.send(LiveInput::Shutdown(None));
        }
    }
}

/// Hands every concluded stall to the monitor task (which opens its
/// incident), beside the ladder forwarder.
struct ConclusionTap(mpsc::UnboundedSender<StallConclusion>);

impl EventEmitter for ConclusionTap {
    fn emit(&self, event: AntiHaltingEvent) {
        if let AntiHaltingEvent::StallConcluded { conclusion, .. } = event {
            let _ = self.0.send(conclusion);
        }
    }

    fn is_active(&self) -> bool {
        !self.0.is_closed()
    }
}

/// One monitored command.
struct LiveCommand {
    monitor: AntiHaltingMonitor,
    pid: u32,
    /// The process's start time when monitoring began (its identity across
    /// pid reuse), when it could be read.
    started_at: Option<SystemTime>,
    members: Vec<u32>,
    /// When a check first found the process gone ([`GONE_GRACE`]).
    gone_since: Option<Instant>,
    /// The command tree's first standard-output bytes, until it is decided
    /// whether the command speaks a protocol ([`speaks_protocol`]); `None`
    /// once decided.
    stdout_probe: Option<Vec<u8>>,
    /// The process's exit, observed where the shim reports no end
    /// (Windows); `None` elsewhere.
    exit_watch: Option<exit_watch::ExitWatch>,
}

/// A process known to be the agent: the agent's own runtime, the plumbing
/// that launches it, and what it runs that is not a command.
#[derive(Debug, Clone, Copy, Default)]
struct AgentSide {
    /// Its (latest) image is a shell.
    shell: bool,
    /// Agent-side only because an agent-side process started it and it is
    /// not a command string — which a **forked** process is until it
    /// executes its program: the shim in the forked child reports it with
    /// its parent's own argument vector first. When it then executes a
    /// command string, it is a command after all.
    by_parentage: bool,
    /// One of the agent's internal shells ([`StartMarks::internal`]: a hook,
    /// a shell-environment snapshot, a helper's package script) or started
    /// inside one: nothing in it is a command.
    internal: bool,
}

impl AgentSide {
    /// The agent itself or its launch plumbing.
    fn launcher(shell: bool) -> Self {
        Self {
            shell,
            ..Self::default()
        }
    }
}

/// What a process's start says about it beyond its image: read from its
/// environment (and, for the agent's internal shells, its argument vector)
/// when the start is reported.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct StartMarks {
    /// An Agent Harbor launcher marked this process as the agent or its
    /// launch wrapper (`ah_command_trace_proto::is_launched_agent`).
    launched_agent: bool,
    /// Why, if it is a shell the agent runs for itself rather than a command
    /// it waits on ([`agent_internal_shell`]).
    internal: Option<&'static str>,
    /// A package runner's script ([`is_package_script`]): launch plumbing.
    package_script: bool,
}

impl StartMarks {
    fn read(args: &[Vec<u8>], env: &[Vec<u8>], ppid: u32) -> Self {
        Self {
            launched_agent: ah_command_trace_proto::is_launched_agent(env, ppid),
            internal: agent_internal_shell(args, env),
            package_script: is_package_script(args, env),
        }
    }
}

/// Where [`LiveCommands::place_ancestry`] found a process.
enum Placed {
    /// Agent-side.
    AgentSide(AgentSide),
    /// In the tree of the monitored command with this key.
    Tree(u64),
    /// Not under the agent (or not placeable).
    Unrelated,
}

/// A concluded stall waiting for the session to show progress.
struct OpenIncident {
    incident: StallIncident,
    stalled: u64,
    /// The commands already running when the stall was concluded: their
    /// normal end is not the intervention working.
    preexisting: HashSet<u64>,
}

/// The monitor task's state.
struct LiveCommands {
    config: AntiHaltingConfig,
    session_id: String,
    engine: Arc<HangDiagnosticEngine>,
    emitter: Option<Arc<dyn EventEmitter>>,
    consumer: Option<tokio::task::JoinHandle<()>>,
    conclusions: mpsc::UnboundedReceiver<StallConclusion>,
    session_events: Option<mpsc::UnboundedSender<RecordedSessionEvent>>,
    agent_host_pid: Option<u32>,
    max_commands: usize,
    commands: HashMap<u64, LiveCommand>,
    root_pids: HashMap<u32, u64>,
    members: HashMap<u32, u64>,
    /// pid → (parent, whether its latest image is a shell), from the starts.
    parents: HashMap<u32, (u32, bool)>,
    supervisors: HashSet<u32>,
    agent_side: HashMap<u32, AgentSide>,
    /// [`LiveCommands::place_ancestry`] is judging ancestors (it does not
    /// recurse).
    placing: bool,
    incidents: VecDeque<OpenIncident>,
    queued_output: Arc<AtomicUsize>,
    capacity_warned: bool,
    agent_side_full_warned: bool,
    identity_mismatch_warned: bool,
}

impl LiveCommands {
    fn new(setup: LiveAntiHaltingSetup, queued_output: Arc<AtomicUsize>) -> Self {
        let LiveAntiHaltingSetup {
            config,
            session_id,
            channel,
            session_events,
            agent_host_pid,
            engine,
            max_commands,
        } = setup;
        let engine = engine.unwrap_or_else(|| {
            Arc::new(HangDiagnosticEngine::for_current_platform(
                config.to_engine_config(),
            ))
        });
        let (tap, conclusions) = mpsc::unbounded_channel();
        let mut emitters: Vec<Arc<dyn EventEmitter>> = vec![Arc::new(ConclusionTap(tap))];
        // M7's class-1 producer, attached to every monitor of the session.
        let consumer = match channel {
            Some(channel) => {
                let (forwarder, ladder) = LadderEventForwarder::channel();
                emitters.push(Arc::new(forwarder));
                Some(tokio::spawn(channel.run(ladder)))
            }
            None => {
                info!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    session_id = %session_id,
                    "no notification channel for this session; concluded stalls are persisted \
                     and logged but reach no agent queue"
                );
                None
            }
        };
        info!(
            component = "ah-agents",
            operation = "live_anti_halting",
            session_id = %session_id,
            initial_timeout_ms = config.initial_timeout.as_millis() as u64,
            max_extensions = config.max_timeout_extensions,
            evidence_dir = %config.evidence_dir.display(),
            "monitoring the session's live commands"
        );
        Self {
            config,
            session_id,
            engine,
            emitter: Some(Arc::new(BroadcastEventEmitter::new(emitters))),
            consumer,
            conclusions,
            session_events,
            agent_host_pid,
            max_commands,
            commands: HashMap::new(),
            root_pids: HashMap::new(),
            members: HashMap::new(),
            parents: HashMap::new(),
            supervisors: HashSet::new(),
            agent_side: HashMap::new(),
            placing: false,
            incidents: VecDeque::new(),
            queued_output,
            capacity_warned: false,
            agent_side_full_warned: false,
            identity_mismatch_warned: false,
        }
    }

    async fn run(mut self, mut inputs: mpsc::UnboundedReceiver<LiveInput>) {
        let mut tick = tokio::time::interval(self.config.sampling_interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                input = inputs.recv() => match input {
                    Some(LiveInput::Shutdown(done)) => {
                        self.finish().await;
                        if let Some(done) = done {
                            let _ = done.send(());
                        }
                        return;
                    }
                    Some(input) => self.handle(input),
                    None => {
                        self.finish().await;
                        return;
                    }
                },
                _ = tick.tick() => self.check(),
            }
        }
    }

    fn handle(&mut self, input: LiveInput) {
        match input {
            LiveInput::Start {
                command_id,
                pid,
                ppid,
                executable,
                args,
                marks,
            } => self.started(command_id, pid, ppid, &executable, &args, marks),
            LiveInput::Output {
                command_id,
                stream,
                data,
            } => {
                self.queued_output.fetch_sub(data.len(), Ordering::Relaxed);
                self.output(command_id, stream, &data);
            }
            LiveInput::End {
                command_id,
                exit_code,
                signal,
            } => self.ended(command_id, exit_code, signal),
            LiveInput::FileWrite {
                command_id,
                path,
                bytes_written,
            } => self.file_written(command_id, &path, bytes_written),
            LiveInput::Shutdown(_) => {}
        }
        self.take_conclusions();
    }

    /// The monitored command `command_id` names: the command itself, or the
    /// command whose tree the process it names belongs to.
    fn attribute(&self, command_id: u64) -> Option<u64> {
        if command_id == UNATTRIBUTED_COMMAND_ID {
            return None;
        }
        if self.commands.contains_key(&command_id) {
            return Some(command_id);
        }
        let pid = u32::try_from(command_id).ok()?;
        self.root_pids.get(&pid).or_else(|| self.members.get(&pid)).copied()
    }

    fn started(
        &mut self,
        command_id: u64,
        pid: u32,
        ppid: u32,
        executable: &str,
        args: &[String],
        marks: StartMarks,
    ) {
        let key = if command_id == UNATTRIBUTED_COMMAND_ID {
            u64::from(pid)
        } else {
            command_id
        };
        let shell = is_shell_image(executable, args);
        // Not the arguments: a command line can carry credentials.
        tracing::trace!(
            component = "ah-agents",
            operation = "live_anti_halting",
            pid,
            ppid,
            command_id,
            launched_agent = marks.launched_agent,
            internal = marks.internal,
            executable,
            "a traced process started"
        );
        if self.parents.len() >= MAX_REMEMBERED_PARENTS {
            self.parents.clear();
            self.supervisors.clear();
        }
        self.parents.insert(pid, (ppid, shell));
        if COMMAND_SUPERVISOR_ARGUMENT.is_some_and(|marker| args.iter().any(|arg| arg == marker)) {
            self.supervisors.insert(pid);
        }

        // An Agent Harbor launcher marked it: the agent (or its launch
        // wrapper), and everything between it and the host launches it.
        if marks.launched_agent {
            self.agent_launched(pid, ppid, shell);
            return;
        }

        let command_string = invokes_shell_command(executable, args);
        let description = describe(executable, args);

        // A later report about a monitored process (it exec'ed, or reported
        // itself after its parent did) re-describes the same command.
        if let Some(command) = self.commands.get_mut(&key) {
            if is_agent_harbor_monitor(executable, args) {
                self.release(
                    key,
                    "it runs Agent Harbor's `ah agent monitor`, which waits by design",
                );
                return;
            }
            if command.monitor.active_command() != Some(description.as_str()) {
                let _ = command.monitor.update_command(description);
            }
            return;
        }
        // An agent-side process that exec'ed is still agent-side — unless it
        // was one only by parentage, and what it executes now is a command
        // string: a forked child reports itself with its parent's argv before
        // it executes what it runs.
        if let Some(side) = self.agent_side.get_mut(&pid) {
            // What it executes may show it is one of the agent's internal
            // shells (a forked child executing a hook): so is all it runs.
            if marks.internal.is_some() {
                side.internal = true;
            }
            if side.by_parentage && !side.internal && command_string {
                self.agent_side.remove(&pid);
            } else {
                side.shell = shell;
                return;
            }
        }
        // A process started inside a monitored command's tree is part of it.
        if let Some(root) = self.tree_of(ppid) {
            self.join_tree(root, pid, executable, args);
            return;
        }
        // The recorded command is the agent.
        if self.is_recorded_command(ppid) {
            self.insert_agent_side(pid, AgentSide::launcher(shell));
            return;
        }

        // Its parent's place. Without an agent host (a synthetic feed) every
        // command-string shell outside a monitored tree is a command.
        let parent = match self.agent_side.get(&ppid).copied() {
            Some(side) => side,
            None if self.agent_host_pid.is_none() => {
                if !command_string {
                    return;
                }
                AgentSide::default()
            }
            // Placed later, if a shell it starts needs it to be.
            None if !command_string => return,
            None => match self.place_ancestry(ppid) {
                Placed::AgentSide(side) => side,
                Placed::Tree(root) => {
                    self.join_tree(root, pid, executable, args);
                    return;
                }
                Placed::Unrelated => {
                    debug!(
                        component = "ah-agents",
                        operation = "live_anti_halting",
                        pid,
                        ppid,
                        "a shell started outside the agent's process tree; not a command"
                    );
                    return;
                }
            },
        };
        // Everything the agent runs that is not a command string is the
        // agent's own runtime — a relaunch of itself, the native binary its
        // package wrapper starts, a language or MCP server — and nothing
        // inside one of its internal shells is a command.
        if parent.internal || !command_string {
            self.insert_agent_side(
                pid,
                AgentSide {
                    shell,
                    by_parentage: true,
                    internal: parent.internal,
                },
            );
            return;
        }
        if marks.package_script {
            debug!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id = %self.session_id,
                pid,
                "not monitoring a shell for stalls: it is a package runner's script starting a \
                 package's program (the agent, or a helper such as an MCP server); what that \
                 program runs is monitored"
            );
            self.insert_agent_side(pid, AgentSide::launcher(shell));
            return;
        }
        if let Some(reason) = marks.internal {
            debug!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id = %self.session_id,
                pid,
                "not monitoring a shell for stalls: {reason}"
            );
            self.insert_agent_side(
                pid,
                AgentSide {
                    shell,
                    by_parentage: false,
                    internal: true,
                },
            );
            return;
        }
        self.start_monitoring(key, pid, ppid, description);
    }

    /// Start a monitor for the command `key`, process `pid`, started by the
    /// agent's `ppid`.
    fn start_monitoring(&mut self, key: u64, pid: u32, ppid: u32, description: String) {
        if self.commands.len() >= self.max_commands {
            if !self.capacity_warned {
                self.capacity_warned = true;
                warn!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    session_id = %self.session_id,
                    max_commands = self.max_commands,
                    "too many concurrent commands; further commands are not monitored for \
                     stalls until some end"
                );
            }
            return;
        }
        // The process's identity, so its end is noticed even if nothing
        // reports it — and so a recycled pid is never mistaken for it. A pid
        // whose process here has another parent than the one reported is not
        // this process (the shim ran in a PID namespace): it cannot be
        // inspected, so it is not monitored.
        let started_at = match self.engine.inspector().get_process_info(pid) {
            Ok(info) if info.state == ProcessState::Zombie => return,
            Ok(info) if ppid != 0 && info.ppid != ppid => {
                if !self.identity_mismatch_warned {
                    self.identity_mismatch_warned = true;
                    warn!(
                        component = "ah-agents",
                        operation = "live_anti_halting",
                        session_id = %self.session_id,
                        pid,
                        reported_ppid = ppid,
                        host_ppid = info.ppid,
                        "a traced process's reported parent is not its parent on this host (a \
                         PID namespace?); such commands cannot be inspected and are not \
                         monitored for stalls"
                    );
                }
                return;
            }
            Ok(info) => Some(info.start_time),
            Err(InspectError::ProcessNotFound(_) | InspectError::ProcessExited(_)) => return,
            Err(_) => None,
        };
        let mut monitor =
            AntiHaltingMonitor::with_engine(self.config.clone(), Arc::clone(&self.engine));
        if let Some(emitter) = &self.emitter {
            monitor.set_event_emitter(Arc::clone(emitter));
        }
        if let Err(error) = monitor.start_command(pid, description) {
            warn!(
                component = "ah-agents",
                operation = "live_anti_halting",
                pid,
                "could not start monitoring a command: {error}"
            );
            return;
        }
        debug!(
            component = "ah-agents",
            operation = "live_anti_halting",
            session_id = %self.session_id,
            pid,
            command_key = key,
            "monitoring a command"
        );
        self.root_pids.insert(pid, key);
        self.commands.insert(
            key,
            LiveCommand {
                monitor,
                pid,
                started_at,
                members: Vec::new(),
                gone_since: None,
                stdout_probe: Some(Vec::new()),
                exit_watch: exit_watch::ExitWatch::open(pid),
            },
        );
        self.adopt_children_of(key, pid);
    }

    /// `pid` was started inside the tree of the monitored command `root`.
    fn join_tree(&mut self, root: u64, pid: u32, executable: &str, args: &[String]) {
        if self.members.contains_key(&pid) || self.root_pids.contains_key(&pid) {
            return;
        }
        if is_agent_harbor_monitor(executable, args) {
            self.release(
                root,
                "it runs Agent Harbor's `ah agent monitor`, which waits by design",
            );
            return;
        }
        if let Some(command) = self.commands.get_mut(&root) {
            if command.members.len() < MAX_TREE_MEMBERS {
                command.members.push(pid);
                self.members.insert(pid, root);
            }
        }
    }

    /// Place `ppid` — a process the reports have not placed yet: its start
    /// not reported yet (each process reports on its own connection, so a
    /// child can be heard of first), or never (an untraced image between
    /// traced ones) — by walking up its ancestry with the inspector to a
    /// process that is placed, then judging each process on the way down as
    /// if its start had been reported, from what the inspector reads of it.
    fn place_ancestry(&mut self, ppid: u32) -> Placed {
        if self.placing {
            return Placed::Unrelated;
        }
        let mut chain = Vec::new();
        let mut current = ppid;
        let mut reached = false;
        for _ in 0..MAX_LAUNCH_HOPS {
            if current <= 1 {
                break;
            }
            if Some(current) == self.agent_host_pid
                || self.agent_side.contains_key(&current)
                || self.tree_of(current).is_some()
            {
                reached = true;
                break;
            }
            chain.push(current);
            current = match self.parents.get(&current) {
                Some((parent, _)) => *parent,
                None => match self.engine.inspector().get_process_info(current) {
                    Ok(info) => info.ppid,
                    Err(_) => break,
                },
            };
        }
        if !reached {
            return Placed::Unrelated;
        }
        self.placing = true;
        for &pid in chain.iter().rev() {
            let Ok(info) = self.engine.inspector().get_process_info(pid) else {
                break;
            };
            let executable = info.exe.to_string_lossy().into_owned();
            self.started(
                u64::from(pid),
                pid,
                info.ppid,
                &executable,
                &info.cmdline,
                StartMarks::default(),
            );
        }
        self.placing = false;
        if let Some(root) = self.tree_of(ppid) {
            return Placed::Tree(root);
        }
        match self.agent_side.get(&ppid) {
            Some(side) => Placed::AgentSide(*side),
            None => Placed::Unrelated,
        }
    }

    /// The monitored command whose tree `pid` is the root or a member of.
    fn tree_of(&self, pid: u32) -> Option<u64> {
        self.root_pids.get(&pid).or_else(|| self.members.get(&pid)).copied()
    }

    /// Remember `pid` as agent-side. Entries leave at their process's end;
    /// a full table first forgets the processes that are gone without a
    /// reported end.
    fn insert_agent_side(&mut self, pid: u32, side: AgentSide) {
        if self.agent_side.len() >= MAX_AGENT_SIDE && !self.agent_side.contains_key(&pid) {
            let inspector = self.engine.inspector();
            self.agent_side.retain(|known, _| inspector.get_process_info(*known).is_ok());
        }
        if self.agent_side.len() >= MAX_AGENT_SIDE && !self.agent_side.contains_key(&pid) {
            if !self.agent_side_full_warned {
                self.agent_side_full_warned = true;
                warn!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    session_id = %self.session_id,
                    "too many agent-side processes are remembered; shells further ones start \
                     are not taken for commands"
                );
            }
            return;
        }
        self.agent_side.insert(pid, side);
    }

    /// `pid`, started by `ppid`, was marked by an Agent Harbor launcher as
    /// the agent or its launch wrapper. It is agent-side, and so is every
    /// process between it and the agent host: they launch it. A command
    /// those were taken for (a launch wrapper is a command-string shell) is
    /// released.
    fn agent_launched(&mut self, pid: u32, ppid: u32, shell: bool) {
        if let Some(root) = self.tree_of(pid) {
            self.release(root, "it is the agent's launcher");
        }
        self.insert_agent_side(pid, AgentSide::launcher(shell));
        let mut current = ppid;
        for _ in 0..MAX_LAUNCH_HOPS {
            if current == 0 || Some(current) == self.agent_host_pid {
                break;
            }
            if let Some(root) = self.tree_of(current) {
                self.release(root, "it launches the agent");
            }
            if self.agent_side.get(&current).is_some_and(|side| !side.by_parentage) {
                break;
            }
            let (parent, shell) = match self.parents.get(&current).copied() {
                Some(known) => known,
                None => match self.engine.inspector().get_process_info(current) {
                    Ok(info) => (
                        info.ppid,
                        is_shell_image(&info.exe.to_string_lossy(), &info.cmdline),
                    ),
                    Err(_) => {
                        self.insert_agent_side(current, AgentSide::launcher(false));
                        break;
                    }
                },
            };
            self.insert_agent_side(current, AgentSide::launcher(shell));
            current = parent;
        }
        debug!(
            component = "ah-agents",
            operation = "live_anti_halting",
            session_id = %self.session_id,
            pid,
            ppid,
            "an Agent Harbor launcher started the agent; it and its launchers are not commands"
        );
    }

    /// Stop monitoring `key` without treating it as ended: it was not a
    /// command (`reason`). A stall concluded for it is dropped unconfirmed.
    fn release(&mut self, key: u64, reason: &str) {
        let Some(mut command) = self.commands.remove(&key) else {
            return;
        };
        self.root_pids.remove(&command.pid);
        for member in &command.members {
            self.members.remove(member);
        }
        let _ = command.monitor.stop_command(None);
        self.take_conclusions();
        self.incidents.retain(|open| open.stalled != key);
        info!(
            component = "ah-agents",
            operation = "live_anti_halting",
            session_id = %self.session_id,
            pid = command.pid,
            "not monitoring a process for stalls: {reason}"
        );
    }

    /// Fold into the new command `key` (process `pid`) the processes whose
    /// start reached the monitor first although they were started inside
    /// it — the shim reports each process on its own connection, so a
    /// shell's forked subshell can be reported before the shell: any command
    /// that was taken for one meanwhile (a command whose stall was already
    /// concluded stays as it is: its line stands until it ends), and the
    /// processes already known to descend from it.
    fn adopt_children_of(&mut self, key: u64, pid: u32) {
        let mut descendants = Vec::new();
        let mut frontier = vec![pid];
        while let Some(parent) = frontier.pop() {
            for (child, (child_parent, _)) in &self.parents {
                if *child_parent == parent
                    && *child != pid
                    && !descendants.contains(child)
                    && descendants.len() < MAX_TREE_MEMBERS
                    && !self.agent_side.contains_key(child)
                    && !self.members.contains_key(child)
                    && !self.root_pids.contains_key(child)
                {
                    descendants.push(*child);
                    frontier.push(*child);
                }
            }
        }
        if let Some(command) = self.commands.get_mut(&key) {
            for member in descendants {
                if command.members.len() < MAX_TREE_MEMBERS {
                    command.members.push(member);
                    self.members.insert(member, key);
                }
            }
        }
        let adopted: Vec<u64> = self
            .commands
            .iter()
            .filter(|(other, command)| {
                **other != key
                    && self.parents.get(&command.pid).map(|(parent, _)| *parent) == Some(pid)
                    && !self.incidents.iter().any(|open| open.stalled == **other)
            })
            .map(|(other, _)| *other)
            .collect();
        for other in adopted {
            let Some(mut child) = self.commands.remove(&other) else {
                continue;
            };
            let _ = child.monitor.stop_command(None);
            self.root_pids.remove(&child.pid);
            let mut moved = vec![child.pid];
            moved.append(&mut child.members);
            if let Some(command) = self.commands.get_mut(&key) {
                for member in moved {
                    if command.members.len() < MAX_TREE_MEMBERS {
                        command.members.push(member);
                        self.members.insert(member, key);
                    }
                }
            }
        }
    }

    /// Whether a process started by `ppid` is the recorded command: `ppid`
    /// is the agent's host, or the command supervisor the host started for
    /// the recording.
    fn is_recorded_command(&self, ppid: u32) -> bool {
        let Some(host) = self.agent_host_pid else {
            return false;
        };
        if ppid == host {
            return true;
        }
        let grandparent =
            self.parents.get(&ppid).map(|(parent, _)| *parent).or_else(|| {
                self.engine.inspector().get_process_info(ppid).ok().map(|info| info.ppid)
            });
        grandparent == Some(host) && self.is_command_supervisor(ppid)
    }

    /// Whether `pid` is the recorder's command supervisor.
    fn is_command_supervisor(&self, pid: u32) -> bool {
        let Some(marker) = COMMAND_SUPERVISOR_ARGUMENT else {
            return false;
        };
        self.supervisors.contains(&pid)
            || self
                .engine
                .inspector()
                .get_process_info(pid)
                .is_ok_and(|info| info.cmdline.iter().any(|arg| arg == marker))
    }

    fn output(&mut self, command_id: u64, stream: u8, data: &[u8]) {
        let Some(key) = self.attribute(command_id) else {
            return;
        };
        // A stdio protocol peer (an MCP or language server the agent launched
        // through a shell) shows itself in its first message, and is released
        // long before any deadline.
        let mut protocol = None;
        if let Some(command) = self.commands.get_mut(&key) {
            if stream == STDOUT_STREAM {
                if let Some(probe) = command.stdout_probe.as_mut() {
                    let room = MAX_PROTOCOL_PROBE_BYTES.saturating_sub(probe.len());
                    probe.extend_from_slice(&data[..data.len().min(room)]);
                    match speaks_protocol(probe, probe.len() >= MAX_PROTOCOL_PROBE_BYTES) {
                        Some(true) => protocol = Some(()),
                        Some(false) => command.stdout_probe = None,
                        None => {}
                    }
                }
            }
        }
        if protocol.is_some() {
            self.release(
                key,
                "it speaks JSON-RPC on its standard output: a server the agent talks to (an MCP \
                 or language server), not a command it waits on",
            );
            return;
        }
        if let Some(command) = self.commands.get_mut(&key) {
            match command.monitor.process_output(data) {
                Ok(Some(feedback)) => debug!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    pid = command.pid,
                    kind = ?feedback.kind,
                    "the output guard reported on a command's output"
                ),
                Ok(None) => {}
                Err(error) => debug!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    pid = command.pid,
                    "the output guard could not take a chunk: {error}"
                ),
            }
        }
    }

    fn ended(&mut self, command_id: u64, exit_code: Option<i32>, signal: Option<i32>) {
        if let Some(pid) = u32::try_from(command_id).ok().filter(|pid| *pid != 0) {
            // An agent-side process ended; its pid may name another process
            // next.
            self.agent_side.remove(&pid);
        }
        if command_id != UNATTRIBUTED_COMMAND_ID && self.commands.contains_key(&command_id) {
            self.finish_command(command_id, exit_code, signal);
            return;
        }
        // A member of a command's tree ended: it no longer belongs to it.
        if let Some(pid) = u32::try_from(command_id).ok().filter(|pid| *pid != 0) {
            if let Some(root) = self.members.remove(&pid) {
                if let Some(command) = self.commands.get_mut(&root) {
                    command.members.retain(|member| *member != pid);
                }
            }
        }
    }

    fn file_written(&mut self, command_id: u64, path: &str, bytes_written: u64) {
        if let Some(command) =
            self.attribute(command_id).and_then(|key| self.commands.get_mut(&key))
        {
            command.monitor.record_file_write(path);
        }
        self.confirm(
            &RecoveryAction::FileWritten {
                path,
                bytes_written,
            },
            None,
        );
    }

    /// Stop monitoring `key`: the monitor's `ProgressMonitoringStopped`
    /// retracts a standing conclusion, and the end is offered to the open
    /// incidents.
    fn finish_command(&mut self, key: u64, exit_code: Option<i32>, signal: Option<i32>) {
        let Some(mut command) = self.commands.remove(&key) else {
            return;
        };
        self.root_pids.remove(&command.pid);
        for member in &command.members {
            self.members.remove(member);
        }
        let monitor_code = exit_code.filter(|_| signal.is_none());
        if let Err(error) = command.monitor.stop_command(monitor_code) {
            debug!(
                component = "ah-agents",
                operation = "live_anti_halting",
                pid = command.pid,
                "stopping a command's monitor: {error}"
            );
        }
        debug!(
            component = "ah-agents",
            operation = "live_anti_halting",
            session_id = %self.session_id,
            pid = command.pid,
            exit_code = ?exit_code,
            signal = ?signal,
            "a monitored command ended"
        );
        self.take_conclusions();
        self.confirm(
            &RecoveryAction::CommandEnded { exit_code, signal },
            Some(key),
        );
    }

    /// Offer `action` to the open incidents; each one it is attributable to
    /// and shows progress for is confirmed and closed.
    fn confirm(&mut self, action: &RecoveryAction<'_>, ended: Option<u64>) {
        let mut confirmed = Vec::new();
        self.incidents.retain(|open| {
            let attributable = match ended {
                Some(key) => key == open.stalled || !open.preexisting.contains(&key),
                None => true,
            };
            match attributable.then(|| open.incident.try_confirm(action)).flatten() {
                Some(event) => {
                    confirmed.push((open.incident.clone(), event));
                    false
                }
                None => true,
            }
        });
        for (incident, event) in confirmed {
            info!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id = %incident.session_id,
                intervention_id = %incident.intervention_id,
                stall_type = %incident.stall_type,
                "the session resumed forward progress after a concluded stall"
            );
            if let Some(emitter) = &self.emitter {
                emitter.emit(event.clone());
            }
            match (event.to_session_event(), &self.session_events) {
                (Some(recorded), Some(events)) => {
                    if events.send(recorded).is_err() {
                        warn!(
                            component = "ah-agents",
                            operation = "live_anti_halting",
                            intervention_id = %incident.intervention_id,
                            "the session's event sink is gone; a resume-confirmed event is not \
                             recorded"
                        );
                    }
                }
                (Some(_), None) => debug!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    intervention_id = %incident.intervention_id,
                    "no session event sink; the resume-confirmed event is only logged"
                ),
                (None, _) => {}
            }
        }
    }

    /// Open an incident for every stall concluded since the last look.
    fn take_conclusions(&mut self) {
        while let Ok(conclusion) = self.conclusions.try_recv() {
            let Some(stalled) = self.commands.iter().find_map(|(key, command)| {
                (command.monitor.active_command_id()
                    == Some(conclusion.subject.command_id.as_str()))
                .then_some(*key)
            }) else {
                continue;
            };
            let incident = StallIncident::open_for(self.session_id.clone(), &conclusion);
            info!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id = %self.session_id,
                pid = conclusion.subject.pid,
                diagnosis_id = %conclusion.diagnosis_id,
                intervention_id = %incident.intervention_id,
                category = conclusion.category.code(),
                "concluded a live command's stall; the agent is notified (termination is not \
                 configured)"
            );
            if self.incidents.len() >= MAX_OPEN_INCIDENTS {
                self.incidents.pop_front();
            }
            self.incidents.push_back(OpenIncident {
                incident,
                stalled,
                preexisting: self.commands.keys().copied().filter(|key| *key != stalled).collect(),
            });
        }
    }

    /// One tick: notice commands whose process is gone, and check the rest.
    fn check(&mut self) {
        let mut gone = Vec::new();
        let mut exited = Vec::new();
        for (key, command) in &mut self.commands {
            // Where the shim reports no end (Windows), the process's own exit
            // and exit code end the command.
            if let Some(code) =
                command.exit_watch.as_ref().and_then(exit_watch::ExitWatch::exit_code)
            {
                exited.push((*key, code));
                continue;
            }
            if !still_running(&self.engine, command.pid, command.started_at) {
                let since = *command.gone_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= GONE_GRACE {
                    gone.push(*key);
                }
                continue;
            }
            match command.monitor.check_hang_conditions() {
                Ok(Some(result)) => match result.action {
                    HangAction::TriggerDiagnosis => debug!(
                        component = "ah-agents",
                        operation = "live_anti_halting",
                        pid = command.pid,
                        "a command passed its deadline; diagnosing"
                    ),
                    HangAction::ExtendDeadline(by) => debug!(
                        component = "ah-agents",
                        operation = "live_anti_halting",
                        pid = command.pid,
                        extended_ms = by.as_millis() as u64,
                        "a command is progressing; its deadline was extended"
                    ),
                    // The conclusion is delivered as a notification; a
                    // standing one is re-reported by every check until the
                    // command ends, and nothing more is done about it.
                    HangAction::Kill => {}
                },
                Ok(None) => {}
                Err(error) => debug!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    pid = command.pid,
                    "checking a command: {error}"
                ),
            }
        }
        self.take_conclusions();
        for (key, code) in exited {
            debug!(
                component = "ah-agents",
                operation = "live_anti_halting",
                command_key = key,
                exit_code = code,
                "a monitored command's process exited"
            );
            self.finish_command(key, Some(code), None);
        }
        for key in gone {
            debug!(
                component = "ah-agents",
                operation = "live_anti_halting",
                command_key = key,
                "a monitored command's process is gone without a reported end"
            );
            self.finish_command(key, None, None);
        }
    }

    /// Session end: stop every monitor (retracting standing conclusions),
    /// detach the class-1 producer and wait for it to drain.
    async fn finish(&mut self) {
        let keys: Vec<u64> = self.commands.keys().copied().collect();
        for key in keys {
            if let Some(mut command) = self.commands.remove(&key) {
                let _ = command.monitor.stop_command(None);
            }
        }
        self.root_pids.clear();
        self.members.clear();
        if !self.incidents.is_empty() {
            debug!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id = %self.session_id,
                open = self.incidents.len(),
                "the session ended with stall incidents unconfirmed"
            );
            self.incidents.clear();
        }
        // The monitors are gone; with this last reference the forwarder's
        // sender closes and the producer ends after acting on what it has.
        self.emitter = None;
        if let Some(consumer) = self.consumer.take() {
            if tokio::time::timeout(CHANNEL_DRAIN_TIMEOUT, consumer).await.is_err() {
                warn!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    session_id = %self.session_id,
                    "the notification channel did not drain within {} s; standing stall \
                     notifications may not have been retracted",
                    CHANNEL_DRAIN_TIMEOUT.as_secs()
                );
            }
        }
    }
}

/// Whether the process `pid` monitoring started on is still running: present,
/// not a zombie, and (when its start time was read) still the same process.
/// A process that cannot be inspected is assumed running — its end will be
/// reported.
fn still_running(engine: &HangDiagnosticEngine, pid: u32, started_at: Option<SystemTime>) -> bool {
    match engine.inspector().get_process_info(pid) {
        Ok(info) => {
            info.state != ProcessState::Zombie
                && started_at.is_none_or(|started| started == info.start_time)
        }
        Err(InspectError::ProcessNotFound(_) | InspectError::ProcessExited(_)) => false,
        Err(_) => true,
    }
}

/// A command description for the monitor and its evidence bundle: the
/// argument vector, shell-quoted, bounded.
fn describe(executable: &str, args: &[String]) -> String {
    let words: Vec<&str> = if args.is_empty() {
        vec![executable]
    } else {
        args.iter().map(String::as_str).collect()
    };
    let mut description = shell_words::join(words);
    if description.len() > MAX_COMMAND_DESCRIPTION {
        let mut cut = MAX_COMMAND_DESCRIPTION;
        while !description.is_char_boundary(cut) {
            cut -= 1;
        }
        description.truncate(cut);
        description.push('…');
    }
    description
}

/// The most file-writing tool calls awaiting their result at once.
const MAX_PENDING_FILE_WRITES: usize = 256;

/// Recognises, in an agent's native session events (the recorder's session
/// watcher), a **file the agent wrote**: the successful result of a
/// file-writing tool call (`Write`, `Edit`, `MultiEdit`, `NotebookEdit`,
/// `str_replace_editor`, `apply_patch`, …) whose target is in its arguments.
///
/// This is the live monitor's source of `FileWrite` observations: the
/// command-trace shim reports no file writes (its `write` hook watches the
/// standard streams only), and an agent's own edits — the clearest sign that
/// a session moved on after a stall — never pass through a traced command at
/// all. A failed tool call wrote nothing and is not reported.
#[derive(Debug, Default)]
pub struct AgentFileWrites {
    pending: HashMap<String, String>,
}

impl AgentFileWrites {
    /// Observe one session entry; returns the path written when `entry`
    /// completes a file-writing tool call successfully.
    pub fn observe(&mut self, entry: &crate::session_watchers::SessionEntryType) -> Option<String> {
        use crate::session_watchers::SessionEntryType;
        match entry {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id: Some(tool_id),
                args,
            } if writes_files(tool_name) => {
                let path = written_path(args)?;
                if self.pending.len() >= MAX_PENDING_FILE_WRITES {
                    self.pending.clear();
                }
                self.pending.insert(tool_id.clone(), path);
                None
            }
            SessionEntryType::ToolResult {
                tool_id, is_error, ..
            } => self.pending.remove(tool_id).filter(|_| !is_error),
            _ => None,
        }
    }
}

/// Whether the tool named `tool_name` writes files (case and separator
/// insensitive).
fn writes_files(tool_name: &str) -> bool {
    let name: String = tool_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    matches!(
        name.as_str(),
        "write"
            | "writefile"
            | "filewrite"
            | "createfile"
            | "edit"
            | "editfile"
            | "multiedit"
            | "notebookedit"
            | "strreplaceeditor"
            | "strreplacebasededittool"
            | "applypatch"
            | "patch"
            | "replace"
    )
}

/// The file a file-writing tool call targets: its path argument, or the first
/// file an `apply_patch` envelope adds, updates or deletes.
fn written_path(args: &serde_json::Value) -> Option<String> {
    for key in [
        "file_path",
        "path",
        "filename",
        "notebook_path",
        "absolute_path",
    ] {
        if let Some(path) = args.get(key).and_then(serde_json::Value::as_str) {
            if !path.is_empty() {
                return Some(path.to_string());
            }
        }
    }
    let patch = args
        .get("input")
        .or_else(|| args.get("patch"))
        .and_then(serde_json::Value::as_str)?;
    patch.lines().find_map(|line| {
        ["*** Add File: ", "*** Update File: ", "*** Delete File: "]
            .iter()
            .find_map(|marker| line.strip_prefix(marker))
            .map(|path| path.trim().to_string())
            .filter(|path| !path.is_empty())
    })
}

/// Why the command-trace shim must not be injected into the recorded
/// command's own image, if it must not: dyld would terminate it
/// (`exec_image_compat`: an `arm64e` image the kernel runs with pointer
/// authentication enabled, a foreign-architecture image, a Node.js single
/// executable application). `command` is resolved on this process's `PATH`.
/// A `#!/usr/bin/env NAME` script whose interpreter takes the shim is not
/// blocked: it is started as [`env_script_launch`] says. Only macOS judges;
/// elsewhere `None`.
#[must_use]
pub fn recorded_image_blocker(command: &str) -> Option<&'static str> {
    recorded_image_blocker_in(command, None)
}

/// [`recorded_image_blocker`] for a command run with the `PATH` `path`
/// (this process's when `None`).
#[must_use]
pub fn recorded_image_blocker_in(
    command: &str,
    path: Option<&std::ffi::OsStr>,
) -> Option<&'static str> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        if env_script_launch(command, &[], path).is_some() {
            return None;
        }
        let search = match path {
            Some(path) => path.to_owned(),
            None => std::env::var_os("PATH")?,
        };
        let resolved =
            exec_image_compat::resolve_in_search_path(command.as_bytes(), search.as_bytes())?;
        match exec_image_compat::injection_verdict(&resolved) {
            exec_image_compat::Verdict::Incompatible(incompatibility) => {
                Some(incompatibility.reason())
            }
            exec_image_compat::Verdict::Compatible | exec_image_compat::Verdict::NotJudged => None,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (command, path);
        None
    }
}

/// How `env` would start a `#!/usr/bin/env NAME` script: the interpreter it
/// would execute, the `argv[0]` it would give it, and the arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvScriptLaunch {
    /// `NAME` resolved through the command's `PATH` as `env`'s `execvp`
    /// resolves it.
    pub interpreter: String,
    /// `NAME` as the script writes it: the `argv[0]` `env` gives the
    /// interpreter.
    pub argv0: String,
    /// `[script, args…]`: what follows `argv[0]`.
    pub args: Vec<String>,
}

/// How to start `command args…` when `command` is a `#!/usr/bin/env NAME`
/// script — how npm installs every Node.js agent CLI — whose interpreter
/// takes the command-trace shim while `/usr/bin/env` does not
/// (`exec_image_compat::env_script_interpreter`, with every condition the
/// kernel and `env` impose: an executable script the caller may run, on a
/// file system that allows it, not set-ID, a `#!` line the kernel accepts):
/// what `env` would execute, minus `env`, so the shim reaches the agent.
/// `command` without a slash is found in `path` (the `PATH` the command runs
/// with; this process's when `None`) as `execvp` finds it. A spawn honours
/// it exactly by executing [`EnvScriptLaunch::interpreter`] with
/// `argv[0]` [`EnvScriptLaunch::argv0`], or by having `execvp` run
/// `argv0` itself with the same `PATH` (which is what `env` does). `None`
/// otherwise (and always off macOS): start the command as given.
#[must_use]
pub fn env_script_launch(
    command: &str,
    args: &[String],
    path: Option<&std::ffi::OsStr>,
) -> Option<EnvScriptLaunch> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let search = match path {
            Some(path) => path.to_owned(),
            None => std::env::var_os("PATH")?,
        };
        let script =
            exec_image_compat::resolve_in_search_path(command.as_bytes(), search.as_bytes())?;
        let interpreter =
            exec_image_compat::env_script_interpreter(&script, Some(search.as_bytes()))?;
        Some(EnvScriptLaunch {
            interpreter: interpreter.path.to_str().ok()?.to_owned(),
            argv0: interpreter.name.to_str().ok()?.to_owned(),
            args: std::iter::once(script.to_str().ok()?.to_owned())
                .chain(args.iter().cloned())
                .collect(),
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (command, args, path);
        None
    }
}

/// Agents known not to run with the command-trace shim loaded, by their
/// names (agent software tags, executable names, `ah` launcher subcommands),
/// and why. For these the live monitor cannot observe the agent's commands.
const SHIM_INCOMPATIBLE_AGENTS: &[(&[&str], &str)] = &[
    (
        &["copilot", "github-copilot"],
        "GitHub Copilot CLI is a Node.js single executable application, which aborts when a \
         library is inserted ahead of it, so its commands cannot be traced",
    ),
    (
        &["cursor-agent", "cursor-cli", "cursor"],
        "Cursor CLI's tool commands never complete with the command-trace shim loaded (its \
         transparent request-capture recordings, which load the shim, hang the same way), so its \
         commands are not traced",
    ),
];

/// Why the live Anti-Halting Monitor cannot observe the commands of the agent
/// `command args…` (`agent_software`: the recording's agent tag, when the
/// launcher gave one), if it cannot: the agent is one of
/// [`SHIM_INCOMPATIBLE_AGENTS`].
#[must_use]
pub fn agent_shim_incompatibility(
    command: &str,
    args: &[String],
    agent_software: Option<&str>,
) -> Option<&'static str> {
    let base = |word: &str| {
        let file = word.rsplit(['/', '\\']).next().unwrap_or(word).to_ascii_lowercase();
        file.strip_suffix(".exe").map(str::to_string).unwrap_or(file)
    };
    let words: Vec<&str> =
        std::iter::once(command).chain(args.iter().map(String::as_str)).collect();
    // The agent an `ah` launcher is told to start: `ah <agent> …`,
    // `ah agent start --agent <agent> …`.
    let launcher_agent: Option<String> = (base(command) == "ah")
        .then(|| {
            words
                .windows(2)
                .find_map(|pair| (pair[0] == "--agent").then(|| base(pair[1])))
                .or_else(|| words.iter().find_map(|word| word.strip_prefix("--agent=").map(base)))
                .or_else(|| args.iter().find(|arg| !arg.starts_with('-')).map(|arg| base(arg)))
        })
        .flatten();
    SHIM_INCOMPATIBLE_AGENTS.iter().find_map(|(names, reason)| {
        let named = |candidate: &str| names.contains(&candidate);
        (agent_software.is_some_and(|tag| named(&tag.to_ascii_lowercase()))
            || words.iter().any(|word| {
                let name = base(word);
                named(&name) && name != "cursor"
            })
            || launcher_agent.as_deref().is_some_and(named))
        .then_some(*reason)
    })
}

/// Whether `executable args…` runs a shell on a command string — the form
/// an agent runs a tool command in (see the module documentation).
///
/// The shell may be the program itself or follow a wrapper in the argument
/// vector (`sandbox-exec -p … -- bash -lc …`). The command-string flag must
/// be one of the shell's **leading options**, before its first operand: in
/// `bash -e /nix/store/…/codex -c model=…` (a wrapper script run with Codex's
/// own `-c` overrides) `bash` runs a script file, and the `-c` is the
/// script's. See [`runs_command_string`] for each shell's options.
pub fn invokes_shell_command(executable: &str, args: &[String]) -> bool {
    let words: Vec<&str> =
        std::iter::once(executable).chain(args.iter().map(String::as_str)).collect();
    words.iter().enumerate().any(|(index, word)| {
        shell_name(word).is_some_and(|shell| runs_command_string(shell, &words[index + 1..]))
    })
}

/// The shell `word` names (by its file name, case-insensitively, without a
/// `.exe` suffix), if it is one.
fn shell_name(word: &str) -> Option<&'static str> {
    let file = word.rsplit(['/', '\\']).next()?;
    let name = file.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    SHELLS.iter().copied().find(|shell| *shell == name)
}

/// Whether a process's image is a shell (by its executable or argv[0]; a
/// login shell's argv[0] is `-zsh`).
fn is_shell_image(executable: &str, args: &[String]) -> bool {
    shell_name(executable).is_some()
        || args
            .first()
            .is_some_and(|arg0| shell_name(arg0.strip_prefix('-').unwrap_or(arg0)).is_some())
}

/// Whether `shell`, given the arguments that follow it, runs a command
/// string: the command-string option among its leading options — those
/// before the first operand (or `--`), skipping the values of the options
/// that take one.
///
/// * `sh`, `bash`, `zsh`, `dash`, `ksh`, `mksh`, `ash`: `-c`, alone or in a
///   cluster (`-lc`, `-ec`); `-o`/`+o` and bash's `-O`/`+O` take an option
///   name, bash's `--rcfile`/`--init-file` a file
///   (<https://pubs.opengroup.org/onlinepubs/9799919799/utilities/sh.html>,
///   <https://www.gnu.org/software/bash/manual/bash.html#Invoking-Bash>,
///   <https://zsh.sourceforge.io/Doc/Release/Invocation.html>).
/// * `fish`: `-c`/`--command`; `-C`/`--init-command`, `-d`/`--debug`,
///   `-o`/`--debug-output`, `-f`/`--features`, `--profile`,
///   `--profile-startup` take a value
///   (<https://fishshell.com/docs/current/cmds/fish.html>).
/// * `cmd`: `/c` or `/k` among its leading switches
///   (<https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/cmd>).
/// * `pwsh` / `powershell`: `-Command` (`-c`) or `-EncodedCommand`
///   (`-e`, `-ec`); `-File` (`-f`) runs a script; the parameters that take a
///   value are skipped with it; the first positional argument is a command
///   for Windows PowerShell and a script file for PowerShell 7
///   (<https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_pwsh>,
///   <https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_powershell_exe>).
fn runs_command_string(shell: &str, rest: &[&str]) -> bool {
    let mut words = rest.iter().copied();
    match shell {
        "cmd" => {
            for word in words {
                let Some(switch) = word.strip_prefix('/') else {
                    return false;
                };
                let switch = switch.to_ascii_lowercase();
                if switch.starts_with('c') || switch.starts_with('k') {
                    return true;
                }
            }
            false
        }
        "pwsh" | "powershell" => {
            const COMMAND: &[&str] = &["command", "c", "encodedcommand", "e", "ec", "enc"];
            const FILE: &[&str] = &["file", "f"];
            const TAKES_VALUE: &[&str] = &[
                "executionpolicy",
                "ep",
                "ex",
                "workingdirectory",
                "wd",
                "inputformat",
                "inp",
                "if",
                "outputformat",
                "o",
                "of",
                "windowstyle",
                "w",
                "configurationname",
                "config",
                "custompipename",
                "settingsfile",
                "settings",
                "version",
                "v",
                "psconsolefile",
                "encodedarguments",
                "encodeda",
                "ea",
                "configurationfile",
            ];
            while let Some(word) = words.next() {
                let Some(parameter) = word.strip_prefix('-').or_else(|| word.strip_prefix('/'))
                else {
                    // A positional argument: a command for Windows PowerShell,
                    // a script file for PowerShell 7.
                    return shell == "powershell";
                };
                let parameter = parameter.trim_start_matches('-').to_ascii_lowercase();
                let parameter = parameter.split(':').next().unwrap_or_default();
                if COMMAND.contains(&parameter) {
                    return true;
                }
                if FILE.contains(&parameter) {
                    return false;
                }
                if TAKES_VALUE.contains(&parameter) {
                    let _ = words.next();
                }
            }
            false
        }
        "fish" => {
            while let Some(word) = words.next() {
                if word == "--" || word == "-" {
                    return false;
                }
                if let Some(long) = word.strip_prefix("--") {
                    let (name, inline_value) = match long.split_once('=') {
                        Some((name, _)) => (name, true),
                        None => (long, false),
                    };
                    if name == "command" {
                        return true;
                    }
                    if !inline_value
                        && matches!(
                            name,
                            "init-command"
                                | "debug"
                                | "debug-output"
                                | "features"
                                | "profile"
                                | "profile-startup"
                        )
                    {
                        let _ = words.next();
                    }
                    continue;
                }
                let Some(cluster) = word.strip_prefix('-').filter(|cluster| !cluster.is_empty())
                else {
                    return false;
                };
                for (position, option) in cluster.char_indices() {
                    if option == 'c' {
                        return true;
                    }
                    if matches!(option, 'C' | 'd' | 'o' | 'f') {
                        // The value is the rest of the cluster, or the next word.
                        if position + option.len_utf8() == cluster.len() {
                            let _ = words.next();
                        }
                        break;
                    }
                }
            }
            false
        }
        _ => {
            while let Some(word) = words.next() {
                if word == "--" || word == "-" {
                    return false;
                }
                if let Some(long) = word.strip_prefix("--") {
                    if !long.contains('=') && matches!(long, "rcfile" | "init-file" | "emulate") {
                        let _ = words.next();
                    }
                    continue;
                }
                let (dash, cluster) = match (word.strip_prefix('-'), word.strip_prefix('+')) {
                    (Some(cluster), _) => (true, cluster),
                    (None, Some(cluster)) => (false, cluster),
                    (None, None) => return false,
                };
                if cluster.is_empty() {
                    return false;
                }
                for option in cluster.chars() {
                    if option == 'c' && dash {
                        return true;
                    }
                    if matches!(option, 'o' | 'O') {
                        // `-o name`: the option's name is the next word.
                        let _ = words.next();
                        break;
                    }
                }
            }
            false
        }
    }
}

/// The value of `name` in an environment block (`NAME=value` entries).
fn env_value<'a>(env: &'a [Vec<u8>], name: &str) -> Option<&'a [u8]> {
    env.iter()
        .find_map(|entry| entry.strip_prefix(name.as_bytes())?.strip_prefix(b"="))
}

/// Why a shell the agent starts is one it runs for itself rather than a
/// command it waits on, if it is one — told by what the shell's start shows
/// (its environment, its argument vector), as the agents themselves mark it
/// (references are to their sources), never by guessing at what the command
/// does. Such a shell, and everything it runs, is never monitored:
///
/// * **Agent Harbor's own hooks** — the notification hook
///   (`ah agent notification-hook`), the snapshot hook (`ah agent fs
///   snapshot`) and the compaction observer
///   ([`crate::agent_compaction::launch::OBSERVER_HOOK_PREFIX`]) that Agent
///   Harbor installs into Claude Code, Codex and Gemini CLI, which run them
///   through a shell;
/// * **the agent's harness, not its command tool** — Claude Code sets
///   `AI_AGENT=claude-code_<version>_harness` on itself (so on its hooks,
///   status line, shell-environment snapshot, probes and helper shells, which
///   inherit it) and overrides it with `…_agent` for the shells of its Bash
///   tool (`p8n()` and the tool environment in the 2.1.300 bundle);
/// * **hooks the agents mark** — Gemini CLI runs a hook with
///   `GEMINI_PROJECT_DIR` and without the `GEMINI_CLI=1` its tool shells get
///   (`hookRunner.ts`), Qwen Code with `QWEN_PROJECT_DIR` and without
///   `QWEN_CODE=1`, Grok with `GROK_HOOK_EVENT`;
/// * **shell-environment snapshots and probes** — the login shell Claude Code
///   and Codex start to capture the user's shell into a snapshot file (its
///   script writes `# Snapshot file`; Claude's starts `SNAPSHOT_FILE=`; Codex
///   validates the file with `set -e; . "…/shell_snapshots/…"`), Grok's and
///   Cursor's state captures (`__GROK_INIT_STATE_MARKER__`,
///   `__CURSOR_STATE_MARKER__`), and the environment probes `-c env`,
///   `-c 'env -0'` and `-c 'echo $PATH'` (Claude Code, Goose);
fn agent_internal_shell(args: &[Vec<u8>], env: &[Vec<u8>]) -> Option<&'static str> {
    let strings = args.get(1..).unwrap_or_default();
    let any_string = |test: &dyn Fn(&[u8]) -> bool| strings.iter().any(|arg| test(arg));
    let has = |name: &str| env_value(env, name).is_some();

    if any_string(&|arg| is_agent_harbor_hook_command(arg)) {
        return Some("it is a hook Agent Harbor installed in the agent");
    }
    if env_value(env, "AI_AGENT").is_some_and(|value| value.ends_with(b"_harness")) {
        return Some(
            "the agent's harness started it (AI_AGENT …_harness: a hook, the status line, the \
             shell-environment snapshot, a probe), not its command tool",
        );
    }
    if (has("GEMINI_PROJECT_DIR") && !has("GEMINI_CLI"))
        || (has("QWEN_PROJECT_DIR") && !has("QWEN_CODE"))
        || has("GROK_HOOK_EVENT")
    {
        return Some("it is one of the agent's hooks");
    }
    let snapshot = any_string(&|arg| {
        contains(arg, b"# Snapshot file")
            || arg.starts_with(b"SNAPSHOT_FILE=")
            || (arg.starts_with(b"set -e; . ") && contains(arg, b"shell_snapshots/"))
            || contains(arg, b"__GROK_INIT_STATE_MARKER__")
            || contains(arg, b"__CURSOR_STATE_MARKER__")
    });
    let probe = strings.last().is_some_and(|last| {
        matches!(
            last.as_slice(),
            b"env" | b"env -0" | b"echo $PATH" | b"echo \"$PATH\""
        )
    });
    if snapshot || probe {
        return Some("it captures the user's shell environment for the agent");
    }
    None
}

/// Whether a shell is a package runner's script: npm and `npx`
/// (`@npmcli/run-script`) run a package's script or bin as
/// `sh -c <script>`, exporting `npm_lifecycle_event` and the script as
/// `npm_lifecycle_script`
/// (<https://docs.npmjs.com/cli/v11/using-npm/scripts#environment>). Only a
/// shell whose own command string is that script is the runner's: the
/// agent's commands inherit the variables when the agent itself was started
/// by npm, but their command strings are the agent's. Started by an
/// agent-side process (not inside a command), it is launch plumbing — `npx`
/// starting a package's program: the agent itself when the user starts it
/// with `npx @google/gemini-cli`, or a helper such as an
/// `npx -y @modelcontextprotocol/…` server — never a command the agent waits
/// on; the program it starts is agent-side like any other.
fn is_package_script(args: &[Vec<u8>], env: &[Vec<u8>]) -> bool {
    match (
        env_value(env, "npm_lifecycle_event"),
        env_value(env, "npm_lifecycle_script"),
    ) {
        (Some(_), Some(script)) => {
            !script.is_empty() && args.iter().skip(1).any(|arg| arg.starts_with(script))
        }
        _ => false,
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// Whether the command string `command` runs one of the hooks Agent Harbor
/// installs into agents: `<ah> agent notification-hook …`
/// (`NotificationHookLaunch`), `<ah> agent fs snapshot …` (the snapshot
/// hook), or the compaction observer
/// ([`crate::agent_compaction::launch::OBSERVER_HOOK_PREFIX`]).
fn is_agent_harbor_hook_command(command: &[u8]) -> bool {
    if command.starts_with(crate::agent_compaction::launch::OBSERVER_HOOK_PREFIX.as_bytes()) {
        return true;
    }
    let text = String::from_utf8_lossy(command);
    let words = shell_words::split(&text)
        .unwrap_or_else(|_| text.split_whitespace().map(str::to_owned).collect());
    words.iter().enumerate().any(|(index, word)| {
        let program = word.rsplit(['/', '\\']).next().unwrap_or_default();
        let rest = &words[index + 1..];
        matches!(program, "ah" | "ah.exe")
            && (rest.starts_with(&["agent".to_owned(), "notification-hook".to_owned()])
                || rest.starts_with(&["agent".to_owned(), "fs".to_owned(), "snapshot".to_owned()]))
    })
}

/// Whether `executable args…` is Agent Harbor's own `ah agent monitor`: the
/// session's notification stream, which an agent runs as a background
/// command and which waits for notifications by design.
fn is_agent_harbor_monitor(executable: &str, args: &[String]) -> bool {
    let words: Vec<&str> =
        std::iter::once(executable).chain(args.iter().map(String::as_str)).collect();
    words.iter().enumerate().any(|(index, word)| {
        let program = word.rsplit(['/', '\\']).next().unwrap_or_default();
        matches!(program, "ah" | "ah.exe")
            && words[index + 1..]
                .windows(2)
                .take(8)
                .any(|pair| pair[0] == "agent" && pair[1] == "monitor")
    })
}

/// Whether a command's first standard-output bytes (`head`) show it speaks
/// a JSON-RPC protocol to whoever reads its output — the stdio transport of
/// the Model Context Protocol (newline-delimited JSON-RPC 2.0 messages,
/// <https://modelcontextprotocol.io/specification/2025-06-18/basic/transports#stdio>)
/// or the Language Server Protocol (`Content-Length:`-framed,
/// <https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#headerPart>).
/// `None` while the first line is incomplete (and `complete` is false).
fn speaks_protocol(head: &[u8], complete: bool) -> Option<bool> {
    let start = head.iter().position(|byte| !byte.is_ascii_whitespace())?;
    let head = &head[start..];
    const LSP_HEADER: &[u8] = b"content-length:";
    if head.len() < LSP_HEADER.len() && LSP_HEADER.starts_with(&head.to_ascii_lowercase()) {
        // Possibly the start of an LSP header: decided by the next bytes.
        return if complete { Some(false) } else { None };
    }
    if head.len() >= LSP_HEADER.len() && head[..LSP_HEADER.len()].eq_ignore_ascii_case(LSP_HEADER) {
        return Some(true);
    }
    if head[0] != b'{' {
        return Some(false);
    }
    let line = match head.iter().position(|byte| *byte == b'\n') {
        Some(end) => &head[..end],
        None if complete => head,
        None => return None,
    };
    Some(
        serde_json::from_slice::<serde_json::Value>(line)
            .ok()
            .and_then(|message| message.get("jsonrpc").and_then(|v| v.as_str()).map(|v| v == "2.0"))
            .unwrap_or(false),
    )
}

/// Observing a command's process exit where the shim reports no end.
///
/// The Windows shim reports starts (from its `CreateProcessW` hook) but no
/// ends, so on Windows a process handle is opened when a command starts and
/// a check reads its exit code once it has exited
/// (<https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getexitcodeprocess>).
/// Holding the handle keeps the exit code readable after the process ends,
/// even if nothing else holds one. Elsewhere the shim reports every end (the
/// process's exit hook and its parent's `wait` hook) and nothing is opened.
mod exit_watch {
    #[cfg(windows)]
    pub(super) struct ExitWatch(windows::Win32::Foundation::HANDLE);

    #[cfg(windows)]
    impl ExitWatch {
        /// `STILL_ACTIVE`: what `GetExitCodeProcess` answers for a running
        /// process. A process that exits with this code reads as running
        /// until a check finds its pid gone.
        const STILL_ACTIVE: u32 = 259;

        pub(super) fn open(pid: u32) -> Option<Self> {
            use windows::Win32::Foundation::FALSE;
            use windows::Win32::System::Threading::{
                OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            };
            // SAFETY: a plain query-rights open of a process by id.
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) }
                .ok()
                .map(Self)
        }

        /// The exit code, once the process has exited.
        pub(super) fn exit_code(&self) -> Option<i32> {
            let mut code = 0u32;
            // SAFETY: `self.0` is an open process handle; `code` is writable.
            unsafe { windows::Win32::System::Threading::GetExitCodeProcess(self.0, &mut code) }
                .ok()?;
            (code != Self::STILL_ACTIVE).then_some(code as i32)
        }
    }

    #[cfg(windows)]
    impl Drop for ExitWatch {
        fn drop(&mut self) {
            // SAFETY: the handle was opened by `open` and is closed once.
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }

    #[cfg(not(windows))]
    pub(super) struct ExitWatch;

    #[cfg(not(windows))]
    impl ExitWatch {
        pub(super) fn open(_pid: u32) -> Option<Self> {
            None
        }

        pub(super) fn exit_code(&self) -> Option<i32> {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_string()).collect()
    }

    /// What an agent runs a tool command as is recognised — directly, behind
    /// a wrapper, on every platform's shells, with the command-string option
    /// among the shell's leading options — and what it runs that is not a
    /// command string (a server, a script file, a script given its own `-c`,
    /// an interactive shell) is not.
    #[test]
    fn shell_command_invocations_are_the_monitored_unit() {
        for (executable, argv) in [
            ("/bin/zsh", &["/bin/zsh", "-c", "-l", "npm test"][..]),
            ("/bin/bash", &["bash", "-lc", "cargo build"][..]),
            (
                "/nix/store/x-bash/bin/bash",
                &["bash", "-c", "sleep 600; :"][..],
            ),
            ("/bin/sh", &["sh", "-c", "make"][..]),
            (
                "/bin/bash",
                &["bash", "-eo", "pipefail", "-c", "make | tee log"][..],
            ),
            (
                "/bin/bash",
                &["bash", "--norc", "--rcfile", "x.rc", "-c", "ls"][..],
            ),
            ("/bin/zsh", &["zsh", "-o", "extendedglob", "-c", "ls"][..]),
            (
                "/bin/bash",
                &["bash", "+o", "posix", "-O", "extglob", "-c", "ls"][..],
            ),
            (
                "/usr/bin/sandbox-exec",
                &[
                    "sandbox-exec",
                    "-p",
                    "(version 1)",
                    "--",
                    "/bin/bash",
                    "-lc",
                    "ls",
                ][..],
            ),
            ("/opt/homebrew/bin/fish", &["fish", "-c", "ls"][..]),
            ("/opt/homebrew/bin/fish", &["fish", "--command=ls"][..]),
            (
                "/opt/homebrew/bin/fish",
                &["fish", "-C", "set x 1", "-c", "ls"][..],
            ),
            (
                "C:\\Windows\\System32\\cmd.exe",
                &["cmd.exe", "/C", "dir"][..],
            ),
            (
                "C:\\Windows\\System32\\cmd.exe",
                &["cmd.exe", "/d", "/s", "/c", "\"dir\""][..],
            ),
            (
                "pwsh",
                &["pwsh", "-NoProfile", "-Command", "Get-ChildItem"][..],
            ),
            (
                "pwsh",
                &[
                    "pwsh",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-NonInteractive",
                    "-c",
                    "Get-Item .",
                ][..],
            ),
            (
                "powershell.exe",
                &["powershell.exe", "-NoLogo", "Get-Item ."][..],
            ),
            (
                "powershell.exe",
                &["powershell.exe", "-EncodedCommand", "ZABpAHIA"][..],
            ),
        ] {
            assert!(invokes_shell_command(executable, &args(argv)), "{argv:?}");
        }
        for (executable, argv) in [
            ("/usr/bin/node", &["node", "server.js", "-c"][..]),
            ("/bin/bash", &["bash", "script.sh"][..]),
            ("/bin/zsh", &["-zsh"][..]),
            ("/bin/bash", &["bash", "--norc"][..]),
            ("/usr/local/bin/mcp-server", &["mcp-server", "--stdio"][..]),
            // A nixpkgs wrapper script run with Codex's own `-c` overrides.
            (
                "/nix/store/x-bash/bin/bash",
                &[
                    "bash",
                    "-e",
                    "/nix/store/y-codex/bin/codex",
                    "-c",
                    "model=\"gpt-5\"",
                    "exec",
                ][..],
            ),
            (
                "/bin/bash",
                &["bash", "-o", "errexit", "script.sh", "-c", "x"][..],
            ),
            ("/bin/bash", &["bash", "--", "-c", "x"][..]),
            (
                "/opt/homebrew/bin/fish",
                &["fish", "-C", "-c", "script.fish"][..],
            ),
            (
                "C:\\Windows\\System32\\cmd.exe",
                &["cmd.exe", "/d", "script.cmd", "/c"][..],
            ),
            ("pwsh", &["pwsh", "-File", "s.ps1", "-Command", "x"][..]),
            ("pwsh", &["pwsh", "script.ps1"][..]),
            (
                "/usr/local/bin/npx",
                &["npx", "-y", "@modelcontextprotocol/server-everything"][..],
            ),
        ] {
            assert!(!invokes_shell_command(executable, &args(argv)), "{argv:?}");
        }
    }

    /// The first standard-output message of a stdio MCP or language server
    /// shows what it is; a command's ordinary output does not.
    #[test]
    fn protocol_peers_show_themselves_in_their_first_message() {
        let first = |text: &str, complete: bool| speaks_protocol(text.as_bytes(), complete);
        assert_eq!(
            first(
                "{\"result\":{\"protocolVersion\":\"2025-06-18\"},\"jsonrpc\":\"2.0\",\"id\":0}\n",
                false
            ),
            Some(true),
            "an MCP response (the TypeScript SDK puts `result` first)"
        );
        assert_eq!(
            first(
                "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"",
                false
            ),
            None
        );
        assert_eq!(
            first("Content-Length: 120\r\n\r\n{\"jsonrpc\":\"2.0\"}", false),
            Some(true)
        );
        assert_eq!(first("Content-Len", false), None, "maybe an LSP header");
        assert_eq!(first("Content-Len", true), Some(false));
        assert_eq!(
            first("{\"level\":\"info\",\"msg\":\"compiling\"}\n", false),
            Some(false)
        );
        assert_eq!(
            first("   Compiling ah-agents v0.6.12\n", false),
            Some(false)
        );
        assert_eq!(first("\n\n", false), None, "nothing printed yet");
    }

    /// The agents the command-trace shim cannot run in are recognised in
    /// every launch shape the recorder sees: the agent's own executable, an
    /// `ah` launcher's subcommand or `--agent`, the recording's agent tag.
    #[test]
    fn shim_incompatible_agents_are_recognised() {
        let blocked = |command: &str, argv: &[&str], tag: Option<&str>| {
            agent_shim_incompatibility(command, &args(argv), tag).is_some()
        };
        assert!(blocked(
            "/nix/store/x-copilot/bin/copilot",
            &["--yolo"],
            None
        ));
        assert!(blocked("cursor-agent", &["-p", "fix it"], None));
        assert!(blocked(
            "/usr/local/bin/ah",
            &["copilot", "--no-record"],
            None
        ));
        assert!(blocked(
            "/usr/local/bin/ah",
            &["agent", "start", "--agent", "cursor-cli"],
            None
        ));
        assert!(blocked(
            "/usr/local/bin/ah",
            &["agent", "start", "--agent=copilot"],
            None
        ));
        assert!(blocked(
            "/usr/local/bin/node",
            &["agent.js"],
            Some("cursor-cli")
        ));
        assert!(!blocked(
            "/usr/local/bin/ah",
            &["agent", "start", "--agent", "claude"],
            None
        ));
        assert!(!blocked(
            "/usr/local/bin/claude",
            &["-p", "the cursor moves"],
            None
        ));
        assert!(!blocked("/bin/bash", &["agent.sh"], None));
    }

    /// Agent Harbor's own `ah agent monitor`, however it is spelled.
    #[test]
    fn the_notification_monitor_is_recognised() {
        assert!(is_agent_harbor_monitor(
            "/usr/local/bin/ah",
            &args(&["ah", "agent", "monitor", "--session=s"])
        ));
        assert!(is_agent_harbor_monitor(
            "/nix/store/x/bin/ah",
            &args(&["ah", "--config", "c.toml", "agent", "monitor"])
        ));
        assert!(!is_agent_harbor_monitor(
            "/usr/local/bin/ah",
            &args(&["ah", "agent", "evidence", "show", "monitor"])
        ));
        assert!(!is_agent_harbor_monitor(
            "/usr/bin/top",
            &args(&["top", "agent", "monitor"])
        ));
    }

    const HOST: u32 = 4_000_001;
    const SUPERVISOR: u32 = 4_000_002;
    const LAUNCHER: u32 = 4_000_003;
    const WRAPPER: u32 = 4_000_004;
    const AGENT: u32 = 4_000_005;

    /// A monitor task over a scripted engine whose inspector knows exactly
    /// `processes` (pid, parent).
    fn scripted(host: Option<u32>, max: usize, processes: &[(u32, u32)]) -> LiveCommands {
        let backend = processes.iter().fold(
            ah_hang_diag::engine::mock::MockBackend::new(),
            |backend, (pid, ppid)| backend.with_process(*pid, *ppid, "process"),
        );
        let engine = Arc::new(HangDiagnosticEngine::new(
            Arc::new(backend),
            ah_hang_diag::EngineConfig::default(),
        ));
        let mut setup = LiveAntiHaltingSetup::new(AntiHaltingConfig::default(), "ses_unit")
            .with_engine(engine)
            .with_max_commands(max);
        if let Some(host) = host {
            setup = setup.with_agent_host(host);
        }
        LiveCommands::new(setup, Arc::new(AtomicUsize::new(0)))
    }

    fn start(live: &mut LiveCommands, pid: u32, ppid: u32, argv: &[&str]) {
        start_with_env(live, pid, ppid, argv, &[]);
    }

    /// A start reported with `env` (`NAME=value` entries), read as the bridge
    /// reads a `CommandStart`'s environment.
    fn start_with_env(live: &mut LiveCommands, pid: u32, ppid: u32, argv: &[&str], env: &[&str]) {
        let bytes = |words: &[&str]| -> Vec<Vec<u8>> {
            words.iter().map(|word| word.as_bytes().to_vec()).collect()
        };
        let marks = StartMarks::read(&bytes(argv), &bytes(env), ppid);
        live.started(u64::from(pid), pid, ppid, argv[0], &args(argv), marks);
    }

    fn launched(live: &mut LiveCommands, pid: u32, ppid: u32, argv: &[&str]) {
        let marker = format!("{}={ppid}", ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV);
        start_with_env(live, pid, ppid, argv, &[marker.as_str()]);
    }

    fn monitored(live: &LiveCommands) -> Vec<u32> {
        let mut pids: Vec<u32> = live.commands.values().map(|command| command.pid).collect();
        pids.sort_unstable();
        pids
    }

    /// Which reported processes become monitored commands — shells on a
    /// command string that the agent starts — and how processes join them.
    #[test]
    fn test_live_command_selection_and_attribution() {
        let mut live = scripted(
            Some(HOST),
            2,
            &[
                (5_001, HOST),
                (SUPERVISOR, HOST),
                (5_002, SUPERVISOR),
                (AGENT, HOST),
                (5_003, AGENT),
                (5_004, AGENT),
                (5_005, 5_004),
                (5_006, AGENT),
                (5_007, AGENT),
                (5_008, AGENT),
                (5_009, 5_004),
                (5_100, 5_006),
            ],
        );

        start(&mut live, 5_001, HOST, &["/bin/sh", "-c", "agent"]);
        assert!(
            monitored(&live).is_empty(),
            "a shell the host starts is the recorded command"
        );

        start(
            &mut live,
            SUPERVISOR,
            HOST,
            &[
                "/usr/bin/ah",
                ah_proc_contain::command_supervisor::ARGUMENT,
                "/bin/sh",
                "-c",
                "agent",
            ],
        );
        start(&mut live, 5_002, SUPERVISOR, &["/bin/sh", "-c", "agent"]);
        assert!(
            monitored(&live).is_empty(),
            "so is the recorded command behind the supervisor"
        );

        // The recorded agent: the shells it starts ARE its commands.
        start(&mut live, AGENT, HOST, &["/usr/bin/node", "claude.js"]);
        start(
            &mut live,
            5_003,
            AGENT,
            &["/bin/zsh", "-c", "-l", "npm test"],
        );
        assert_eq!(
            monitored(&live),
            [5_003],
            "a shell the agent starts is a command"
        );
        live.ended(5_003, Some(0), None);
        assert!(monitored(&live).is_empty());

        // A helper the agent runs (`npx` launching an MCP server) is not a
        // command, and neither is the `sh -c` npm runs the server with: its
        // command string is the package script npm exported.
        start(
            &mut live,
            5_004,
            AGENT,
            &["/usr/local/bin/npx", "-y", "@modelcontextprotocol/server-x"],
        );
        start_with_env(
            &mut live,
            5_005,
            5_004,
            &["/bin/sh", "-c", "mcp-server-x --stdio"],
            &[
                "npm_lifecycle_event=npx",
                "npm_lifecycle_script=mcp-server-x",
            ],
        );
        assert!(
            monitored(&live).is_empty(),
            "an npx-launched server is not a command"
        );

        // A command the agent runs, re-described by its exec.
        start(
            &mut live,
            5_006,
            AGENT,
            &["/bin/bash", "-c", "sleep 600; :"],
        );
        assert_eq!(monitored(&live), [5_006]);
        start(&mut live, 5_006, AGENT, &["/bin/sleep", "600"]);
        assert_eq!(
            live.commands.get(&5_006).and_then(|c| c.monitor.active_command()),
            Some("/bin/sleep 600")
        );
        // A process (even a nested shell) started inside it joins it.
        start(&mut live, 5_101, 5_006, &["/usr/bin/make", "-j8"]);
        assert_eq!(
            live.attribute(5_101),
            Some(5_006),
            "a program it runs is in its tree"
        );
        start(&mut live, 5_100, 5_006, &["/bin/sh", "-c", "inner"]);
        assert_eq!(
            monitored(&live),
            [5_006],
            "a nested shell is part of its command"
        );
        assert_eq!(
            live.attribute(5_100),
            Some(5_006),
            "its output is the command's"
        );
        assert_eq!(live.attribute(UNATTRIBUTED_COMMAND_ID), None);
        live.ended(UNATTRIBUTED_COMMAND_ID, Some(0), None);
        assert_eq!(
            monitored(&live),
            [5_006],
            "an unattributed end ends nothing"
        );
        live.ended(5_100, Some(0), None);
        assert_eq!(
            live.attribute(5_100),
            None,
            "an ended member leaves the tree"
        );

        // The concurrency bound.
        start(&mut live, 5_007, AGENT, &["/bin/sh", "-c", "a"]);
        start(&mut live, 5_008, AGENT, &["/bin/sh", "-c", "b"]);
        assert_eq!(
            monitored(&live),
            [5_006, 5_007],
            "at most the configured number at once"
        );

        // A process whose reported parent (the agent) is not its parent here
        // (PID-namespace pids name another host process) is not inspectable:
        // not monitored.
        live.ended(5_007, Some(0), None);
        start(&mut live, 5_009, AGENT, &["/bin/sh", "-c", "b"]);
        assert_eq!(
            monitored(&live),
            [5_006],
            "a mismatched parent is not this process"
        );

        // A process that is already gone is not monitored.
        start(&mut live, 7_777, AGENT, &["/bin/sh", "-c", "gone"]);
        assert_eq!(
            monitored(&live),
            [5_006],
            "a vanished process is not monitored"
        );

        // The command's end stops its monitor.
        live.ended(5_006, Some(0), None);
        assert!(monitored(&live).is_empty());

        // A subshell whose start was reported before its shell's is folded
        // into the shell's command once the shell is reported.
        let mut early = scripted(
            Some(HOST),
            4,
            &[(AGENT, HOST), (6_001, AGENT), (6_002, 6_001)],
        );
        start(&mut early, AGENT, HOST, &["/usr/bin/node", "claude.js"]);
        // Reported first, its parent unknown yet: it waits for its shell.
        start(&mut early, 6_002, 6_001, &["/bin/sh", "-c", "sub"]);
        start(&mut early, 6_001, AGENT, &["/bin/sh", "-c", "outer"]);
        assert_eq!(monitored(&early), [6_001], "one command: the shell");
        assert_eq!(
            early.attribute(6_002),
            Some(6_001),
            "the subshell is part of it"
        );
    }

    /// The production launch shape: the recorded command is Agent Harbor's
    /// launcher, which starts the agent through the `sh -c` stdin-prompt
    /// wrapper. The wrapper (a command-string shell the launcher starts) and
    /// the agent are not commands — the launcher marks the wrapper, the
    /// wrapper marks the agent — and the agent's own shells are. Without the
    /// markers the agent's commands would be members of the wrapper's tree.
    #[test]
    fn test_agent_launch_plumbing_is_never_a_command() {
        let processes = [
            (LAUNCHER, HOST),
            (WRAPPER, LAUNCHER),
            (AGENT, WRAPPER),
            (8_001, AGENT),
            (8_002, AGENT),
        ];
        let wrapper_argv = [
            "/bin/sh",
            "-c",
            ah_agents_prompt_script(),
            "ah-claude-stdin-prompt",
            "/tmp/prompt",
            "/usr/local/bin/claude",
            "--print",
        ];
        let mut live = scripted(Some(HOST), 8, &processes);
        start(
            &mut live,
            LAUNCHER,
            HOST,
            &["/usr/local/bin/ah", "agent", "start", "--no-record"],
        );
        launched(&mut live, WRAPPER, LAUNCHER, &wrapper_argv);
        launched(
            &mut live,
            AGENT,
            WRAPPER,
            &["/usr/local/bin/claude", "--print"],
        );
        start(
            &mut live,
            8_001,
            AGENT,
            &["/bin/zsh", "-c", "-l", "cargo test"],
        );
        assert_eq!(monitored(&live), [8_001], "only the agent's own command");

        // Marks reported after the wrapper was taken for a command: the
        // wrapper is released when the agent shows it is its launcher.
        let mut late = scripted(Some(HOST), 8, &processes);
        start(
            &mut late,
            LAUNCHER,
            HOST,
            &["/usr/local/bin/ah", "agent", "start"],
        );
        start(&mut late, WRAPPER, LAUNCHER, &wrapper_argv);
        assert_eq!(
            monitored(&late),
            [WRAPPER],
            "an unmarked wrapper looks like a command"
        );
        launched(
            &mut late,
            AGENT,
            WRAPPER,
            &["/usr/local/bin/claude", "--print"],
        );
        assert!(
            monitored(&late).is_empty(),
            "the agent's launcher is released"
        );
        start(&mut late, 8_002, AGENT, &["/bin/bash", "-c", "make"]);
        assert_eq!(monitored(&late), [8_002]);

        // A script that runs the agent (the recorded command is a shell):
        // what it runs other than a command string is the agent.
        let mut scripted_agent = scripted(
            Some(HOST),
            8,
            &[
                (LAUNCHER, HOST),
                (AGENT, LAUNCHER),
                (8_001, AGENT),
                (8_003, LAUNCHER),
            ],
        );
        start(
            &mut scripted_agent,
            LAUNCHER,
            HOST,
            &["/bin/bash", "run-agent.sh"],
        );
        start(
            &mut scripted_agent,
            AGENT,
            LAUNCHER,
            &["/usr/local/bin/node", "agent.js"],
        );
        start(
            &mut scripted_agent,
            8_001,
            AGENT,
            &["/bin/bash", "-c", "ls"],
        );
        assert_eq!(monitored(&scripted_agent), [8_001]);
        // A shell's forked child reports itself with the shell's own argv
        // before it executes what it runs; when that is a command string, it
        // is a command.
        start(
            &mut scripted_agent,
            8_003,
            LAUNCHER,
            &["/bin/bash", "run-agent.sh"],
        );
        assert_eq!(
            monitored(&scripted_agent),
            [8_001],
            "a forked child is not a command yet"
        );
        start(
            &mut scripted_agent,
            8_003,
            LAUNCHER,
            &["/bin/bash", "-c", "sleep 600; :"],
        );
        assert_eq!(
            monitored(&scripted_agent),
            [8_001, 8_003],
            "the command it executes is"
        );

        // The marker counts only on the process whose parent it names: the
        // agent's commands inherit it (unmarked here) and stay commands.
        assert!(ah_command_trace_proto::is_launched_agent(
            &[format!("AH_AGENT_LAUNCHED_BY={WRAPPER}").into_bytes()],
            WRAPPER
        ));
        assert!(!ah_command_trace_proto::is_launched_agent(
            &[format!("AH_AGENT_LAUNCHED_BY={WRAPPER}").into_bytes()],
            AGENT
        ));
    }

    /// The shells an agent runs for itself are not commands, nor is anything
    /// they run: Agent Harbor's own hooks (built by the real builders), the
    /// hooks the agents mark as such, Claude Code's harness shells, the
    /// shell-environment snapshots and probes of Claude Code, Codex, Goose and
    /// Grok. The tool shells next to them, which the agents tag as theirs,
    /// are commands.
    #[test]
    fn test_the_agents_internal_shells_are_never_commands() {
        use crate::notification_capability::{HookFormat, NotificationHookLaunch};
        let processes: Vec<(u32, u32)> = std::iter::once((AGENT, HOST))
            .chain((9_501..9_540).map(|pid| (pid, AGENT)))
            .collect();
        let mut live = scripted(Some(HOST), 32, &processes);
        start(&mut live, AGENT, HOST, &["/usr/local/bin/claude"]);
        let mut next = 9_500;
        let mut run = |live: &mut LiveCommands, ppid: u32, argv: &[&str], env: &[&str]| -> u32 {
            next += 1;
            let pid = next;
            start_with_env(live, pid, ppid, argv, env);
            pid
        };
        let notification =
            NotificationHookLaunch::new("/opt/ah/bin/ah", None).command(HookFormat::Codex);
        let snapshot_hook = format!(
            "{} --activity resumed || true",
            crate::snapshot::append_arg_before_stderr_redirection(
                "/opt/ah/bin/ah agent fs snapshot 2>/dev/null",
                "--recorder-socket /tmp/recorder.sock",
            )
        );
        let observer = crate::agent_compaction::launch::hook_command(Path::new("/tmp/ah obs.log"));
        let harness = [
            "AI_AGENT=claude-code_2-1-300_harness",
            "CLAUDE_PROJECT_DIR=/repo",
        ];
        let tool = ["AI_AGENT=claude-code_2-1-300_agent", "CLAUDE_PID=4000005"];
        let internal = [
            run(&mut live, AGENT, &["/bin/zsh", "-lc", &notification], &[]),
            run(
                &mut live,
                AGENT,
                &["/bin/sh", "-c", &snapshot_hook],
                &harness,
            ),
            run(&mut live, AGENT, &["/bin/sh", "-c", &observer], &[]),
            // A user's Claude Code hook.
            run(
                &mut live,
                AGENT,
                &["/bin/sh", "-c", "npx prettier --write src"],
                &harness,
            ),
            // Claude Code's shell snapshot and environment probe.
            run(
                &mut live,
                AGENT,
                &[
                    "/bin/zsh",
                    "-c",
                    "-l",
                    "SNAPSHOT_FILE=/u/.claude/shell-snapshots/snapshot-zsh-1-a.sh\n      \
                     source \"/u/.zshrc\" < /dev/null\n      echo \"# Snapshot file\" >| \"$SNAPSHOT_FILE\"",
                ],
                &[],
            ),
            run(
                &mut live,
                AGENT,
                &["/bin/zsh", "-c", "env"],
                &["CLAUDECODE=1"],
            ),
            // Gemini CLI's, Qwen Code's and Grok's hooks.
            run(
                &mut live,
                AGENT,
                &["bash", "-c", "./notify.sh"],
                &["GEMINI_PROJECT_DIR=/repo"],
            ),
            run(
                &mut live,
                AGENT,
                &["bash", "-c", "./notify.sh"],
                &["QWEN_PROJECT_DIR=/repo"],
            ),
            run(
                &mut live,
                AGENT,
                &["/bin/sh", "-c", "./notify.sh"],
                &["GROK_HOOK_EVENT=pre_tool"],
            ),
            // Codex's shell snapshot and its validation; Goose's PATH probe.
            run(
                &mut live,
                AGENT,
                &[
                    "/bin/zsh",
                    "-lc",
                    "if [[ -n \"${ZDOTDIR-}\" ]]; then :; fi\nprint '# Snapshot file'",
                ],
                &[],
            ),
            run(
                &mut live,
                AGENT,
                &["/bin/zsh", "-c", "set -e; . \"/c/shell_snapshots/t.tmp-1\""],
                &[],
            ),
            run(
                &mut live,
                AGENT,
                &["/bin/bash", "-l", "-i", "-c", "echo $PATH"],
                &[],
            ),
        ];
        assert!(
            monitored(&live).is_empty(),
            "no internal shell is a command: {:?}",
            monitored(&live)
        );
        // Nothing an internal shell runs is a command either.
        let nested = run(
            &mut live,
            internal[3],
            &["/bin/bash", "-c", "sleep 600"],
            &harness,
        );
        assert!(monitored(&live).is_empty());
        // A child the agent forks, executing a hook: internal, and so is what
        // it runs.
        let forked = run(&mut live, AGENT, &["/usr/local/bin/claude"], &[]);
        start_with_env(&mut live, forked, AGENT, &["/bin/sh", "-c", &observer], &[]);
        run(
            &mut live,
            forked,
            &["/bin/bash", "-c", "tail -f /tmp/log"],
            &[],
        );
        assert!(monitored(&live).is_empty(), "{:?}", monitored(&live));

        // The agents' tool shells are commands — also with a hook variable
        // the agent inherited, when they carry the agent's tool tag.
        let commands = [
            run(
                &mut live,
                AGENT,
                &[
                    "/bin/zsh",
                    "-c",
                    "source /u/.claude/shell-snapshots/s.sh 2>/dev/null || true && eval 'npm test' < /dev/null",
                ],
                &tool,
            ),
            run(
                &mut live,
                AGENT,
                &[
                    "/bin/bash",
                    "-c",
                    "shopt -u promptvars nullglob extglob nocaseglob dotglob; make",
                ],
                &["GEMINI_CLI=1", "GEMINI_PROJECT_DIR=/repo"],
            ),
            run(&mut live, AGENT, &["/bin/bash", "-c", "cargo build"], &[]),
        ];
        let mut expected = commands.to_vec();
        expected.sort_unstable();
        assert_eq!(
            monitored(&live),
            expected,
            "internal: {internal:?}, nested: {nested}"
        );
    }

    /// The agent's runtime is every process it runs that is not a command
    /// string, however it is shaped — a relaunch of itself (Gemini CLI), the
    /// native binary its npm wrapper starts (Codex from npm), a child of the
    /// same image, a forked child before it executes — and the shells those
    /// start are its commands. What the reports leave unplaced (a start not
    /// reported yet, an untraced image in between) is placed through the
    /// inspector; a shell outside the agent's tree is not a command; a
    /// package runner's script is plumbing, and the helper it starts runs
    /// commands like any agent-side process.
    #[test]
    fn test_the_agents_runtime_starts_its_commands_whatever_its_shape() {
        let mut live = {
            let backend = ah_hang_diag::engine::mock::MockBackend::new()
                .with_process(AGENT, HOST, "node")
                .with_process(7_001, AGENT, "node")
                .with_process(7_002, 7_001, "bash")
                .with_process(7_011, AGENT, "codex")
                .with_process(7_012, 7_011, "sandbox-exec")
                .with_process(7_013, 7_011, "zsh")
                .with_process(7_021, AGENT, "goose")
                .with_process(7_022, 7_021, "bash")
                .with_process_command(
                    7_031,
                    AGENT,
                    "/nix/store/x-nodejs/bin/node",
                    &["node", "--max-old-space-size=8192", "/opt/gemini/gemini.js"],
                )
                .with_process(7_032, 7_031, "bash")
                .with_process_command(
                    7_041,
                    AGENT,
                    "/usr/bin/env",
                    &["/usr/bin/env", "node", "x.js"],
                )
                .with_process(7_042, 7_041, "bash")
                .with_process(7_050, 1, "launchd-child")
                .with_process(7_051, 7_050, "bash")
                .with_process(7_061, AGENT, "zsh")
                .with_process(7_071, AGENT, "npx")
                .with_process(7_072, 7_071, "sh")
                .with_process(7_073, 7_072, "node")
                .with_process(7_074, 7_073, "bash");
            let engine = Arc::new(HangDiagnosticEngine::new(
                Arc::new(backend),
                ah_hang_diag::EngineConfig::default(),
            ));
            let setup = LiveAntiHaltingSetup::new(AntiHaltingConfig::default(), "ses_unit")
                .with_engine(engine)
                .with_max_commands(32)
                .with_agent_host(HOST);
            LiveCommands::new(setup, Arc::new(AtomicUsize::new(0)))
        };
        start(
            &mut live,
            AGENT,
            HOST,
            &["/nix/store/x-nodejs/bin/node", "/opt/gemini/gemini.js"],
        );

        // Gemini CLI relaunches itself in a child node with a larger heap;
        // the child runs the tools.
        start(
            &mut live,
            7_001,
            AGENT,
            &[
                "/nix/store/x-nodejs/bin/node",
                "--max-old-space-size=8192",
                "/opt/gemini/gemini.js",
            ],
        );
        start(&mut live, 7_002, 7_001, &["/bin/bash", "-c", "ls -la"]);
        assert_eq!(
            monitored(&live),
            [7_002],
            "the relaunched agent's shell is a command"
        );

        // Codex from npm: `codex.js` runs the native binary, which runs the
        // commands (sandboxed or not).
        start(
            &mut live,
            7_011,
            AGENT,
            &["/opt/codex/vendor/aarch64-apple-darwin/codex/codex", "exec"],
        );
        start(
            &mut live,
            7_012,
            7_011,
            &[
                "/usr/bin/sandbox-exec",
                "-p",
                "(version 1)",
                "--",
                "/bin/bash",
                "-lc",
                "cargo test",
            ],
        );
        start(&mut live, 7_013, 7_011, &["/bin/zsh", "-lc", "git status"]);
        assert_eq!(monitored(&live), [7_002, 7_012, 7_013]);

        // A child of the same image running the tools.
        start(
            &mut live,
            7_021,
            AGENT,
            &["/opt/goose/goose", "mcp", "developer"],
        );
        start(&mut live, 7_022, 7_021, &["/bin/bash", "-c", "make"]);
        assert_eq!(monitored(&live), [7_002, 7_012, 7_013, 7_022]);

        // A relaunched agent whose own start is reported after its shell's:
        // placed through the inspector, then judged.
        start(&mut live, 7_032, 7_031, &["/bin/bash", "-c", "npm test"]);
        assert_eq!(monitored(&live), [7_002, 7_012, 7_013, 7_022, 7_032]);
        start(
            &mut live,
            7_031,
            AGENT,
            &[
                "/nix/store/x-nodejs/bin/node",
                "--max-old-space-size=8192",
                "/opt/gemini/gemini.js",
            ],
        );
        assert_eq!(monitored(&live).len(), 5, "its late report changes nothing");

        // An untraced image between the agent and a shell (`/usr/bin/env`,
        // from which the shim is withheld): placed through the inspector.
        start(&mut live, 7_042, 7_041, &["/bin/bash", "-c", "pytest"]);
        assert!(monitored(&live).contains(&7_042), "{:?}", monitored(&live));

        // A shell outside the agent's process tree is not a command.
        start(&mut live, 7_051, 7_050, &["/bin/bash", "-c", "backup.sh"]);
        assert!(!monitored(&live).contains(&7_051));

        // A child the agent forks reports itself with the agent's argv, then
        // executes the command.
        start(
            &mut live,
            7_061,
            AGENT,
            &["/nix/store/x-nodejs/bin/node", "/opt/gemini/gemini.js"],
        );
        assert!(
            !monitored(&live).contains(&7_061),
            "a forked child is not a command yet"
        );
        start(&mut live, 7_061, AGENT, &["/bin/zsh", "-c", "cargo build"]);
        assert!(
            monitored(&live).contains(&7_061),
            "the command it executes is"
        );

        // A package runner's script is plumbing, not a command; the helper it
        // starts (an MCP server) is agent-side, and a shell the helper runs
        // for a tool call is a command the agent waits on.
        let npm = ["npm_lifecycle_event=npx", "npm_lifecycle_script=server-x"];
        start(
            &mut live,
            7_071,
            AGENT,
            &["/usr/local/bin/npx", "-y", "server-x"],
        );
        start_with_env(
            &mut live,
            7_072,
            7_071,
            &["/bin/sh", "-c", "server-x"],
            &npm,
        );
        start_with_env(
            &mut live,
            7_073,
            7_072,
            &["/usr/local/bin/node", "/opt/server-x/index.js"],
            &npm,
        );
        start_with_env(
            &mut live,
            7_074,
            7_073,
            &["/bin/bash", "-c", "pytest -x"],
            &npm,
        );
        let now = monitored(&live);
        assert!(
            !now.contains(&7_072),
            "a package script is not a command: {now:?}"
        );
        assert!(
            !now.contains(&7_073),
            "the helper it starts is not a command: {now:?}"
        );
        assert!(
            now.contains(&7_074),
            "the helper's tool shell is a command: {now:?}"
        );
    }

    /// A full agent-side table forgets the processes that are gone without
    /// a reported end before refusing a new one, so a long session's agent
    /// keeps being recognised.
    #[test]
    fn a_full_agent_side_table_forgets_departed_processes() {
        let mut live = scripted(Some(HOST), 8, &[(AGENT, HOST), (9_901, AGENT)]);
        start(&mut live, AGENT, HOST, &["/usr/local/bin/node", "agent.js"]);
        // Processes that ended without a reported end (none is alive).
        for gone in 100_000.. {
            if live.agent_side.len() >= MAX_AGENT_SIDE {
                break;
            }
            live.agent_side.insert(gone, AgentSide::default());
        }
        start(&mut live, 9_901, AGENT, &["/bin/bash", "-c", "make"]);
        assert_eq!(monitored(&live), [9_901], "the agent is still recognised");
        live.insert_agent_side(9_902, AgentSide::default());
        assert!(
            live.agent_side.contains_key(&9_902),
            "the departed made room"
        );
        assert!(live.agent_side.contains_key(&AGENT), "the live agent stays");
    }

    /// An agent the user starts through `npx` (`npx @google/gemini-cli`):
    /// the recorded command is `npx`, which runs the package's bin through
    /// a package script; the script is plumbing and the agent it starts is
    /// agent-side, so the agent's commands are monitored. A helper the agent
    /// itself starts through `npx` is plumbing in the same way.
    #[test]
    fn test_an_agent_started_through_npx_runs_monitored_commands() {
        const NPX: u32 = 7_101;
        const SCRIPT: u32 = 7_102;
        const GEMINI: u32 = 7_103;
        let mut live = scripted(
            Some(HOST),
            8,
            &[
                (NPX, HOST),
                (SCRIPT, NPX),
                (GEMINI, SCRIPT),
                (7_104, GEMINI),
                (7_105, GEMINI),
                (7_106, 7_105),
                (7_107, 7_106),
            ],
        );
        let launch = ["npm_lifecycle_event=npx", "npm_lifecycle_script=gemini"];
        start(
            &mut live,
            NPX,
            HOST,
            &[
                "/usr/local/bin/node",
                "/usr/local/lib/npx-cli.js",
                "@google/gemini-cli",
            ],
        );
        start_with_env(
            &mut live,
            SCRIPT,
            NPX,
            &["/bin/sh", "-c", "gemini --yolo"],
            &launch,
        );
        start_with_env(
            &mut live,
            GEMINI,
            SCRIPT,
            &["/usr/local/bin/node", "/opt/gemini/gemini.js"],
            &launch,
        );
        assert!(
            monitored(&live).is_empty(),
            "npx, its script and the agent are not commands"
        );
        // The agent's commands inherit the launch's npm variables; their
        // command strings are the agent's own.
        start_with_env(
            &mut live,
            7_104,
            GEMINI,
            &["/bin/bash", "-c", "make test"],
            &launch,
        );
        assert_eq!(
            monitored(&live),
            [7_104],
            "the agent's command is monitored"
        );
        // A helper the agent starts through npx: plumbing too.
        let helper = ["npm_lifecycle_event=npx", "npm_lifecycle_script=mcp-x"];
        start(
            &mut live,
            7_105,
            GEMINI,
            &["/usr/local/bin/node", "/usr/local/lib/npx-cli.js", "mcp-x"],
        );
        start_with_env(
            &mut live,
            7_106,
            7_105,
            &["/bin/sh", "-c", "mcp-x"],
            &helper,
        );
        start_with_env(
            &mut live,
            7_107,
            7_106,
            &["/usr/local/bin/node", "/opt/mcp-x/index.js"],
            &helper,
        );
        assert_eq!(monitored(&live), [7_104]);
    }

    fn ah_agents_prompt_script() -> &'static str {
        crate::prompt_stdin::PROMPT_STDIN_WRAPPER_SCRIPT
    }

    /// A command that turns out to be a stdio server (its first output a
    /// JSON-RPC message), or that runs Agent Harbor's `ah agent monitor`, is
    /// released; a command's ordinary output keeps it monitored.
    #[test]
    fn test_servers_and_the_notification_monitor_are_released() {
        let mut live = scripted(
            Some(HOST),
            8,
            &[
                (AGENT, HOST),
                (9_001, AGENT),
                (9_002, 9_001),
                (9_003, AGENT),
                (9_004, AGENT),
                (9_005, 9_004),
            ],
        );
        start(
            &mut live,
            AGENT,
            HOST,
            &["/usr/local/bin/node", "claude.js"],
        );
        start(
            &mut live,
            9_001,
            AGENT,
            &["/bin/bash", "-c", "exec mcp-server"],
        );
        start(&mut live, 9_002, 9_001, &["/usr/local/bin/mcp-server"]);
        start(&mut live, 9_003, AGENT, &["/bin/bash", "-c", "cargo build"]);
        assert_eq!(monitored(&live), [9_001, 9_003]);
        live.output(9_002, STDOUT_STREAM, b"{\"result\":{},\"jsonrpc\":\"2.0\",");
        assert_eq!(
            monitored(&live),
            [9_001, 9_003],
            "the first line is not complete yet"
        );
        live.output(9_002, STDOUT_STREAM, b"\"id\":0}\n");
        assert_eq!(
            monitored(&live),
            [9_003],
            "a JSON-RPC peer is a server, not a command"
        );
        live.output(9_003, STDOUT_STREAM, b"   Compiling x v0.1.0\n");
        live.output(9_003, STDOUT_STREAM, b"{\"jsonrpc\":\"2.0\"}\n");
        assert_eq!(monitored(&live), [9_003], "only the first output decides");

        start(
            &mut live,
            9_004,
            AGENT,
            &[
                "/bin/zsh",
                "-c",
                "AH_SESSION_ID=s ah agent monitor --session=s",
            ],
        );
        assert_eq!(monitored(&live), [9_003, 9_004]);
        start(
            &mut live,
            9_005,
            9_004,
            &["/usr/local/bin/ah", "agent", "monitor", "--session=s"],
        );
        assert_eq!(
            monitored(&live),
            [9_003],
            "the notification monitor waits by design"
        );
    }

    /// Without an agent host (a synthetic feed) every command-string shell is
    /// a command.
    #[test]
    fn without_a_host_every_command_string_shell_is_a_command() {
        let mut live = scripted(None, 8, &[(9_101, 1), (9_102, 9_101)]);
        start(&mut live, 9_101, 1, &["/usr/local/bin/npx", "server"]);
        start(&mut live, 9_102, 9_101, &["/bin/sh", "-c", "server"]);
        assert_eq!(monitored(&live), [9_102]);
    }

    /// A real `sh -c` process (in its own group), killed with what it
    /// started on drop.
    #[cfg(unix)]
    struct Shell(std::process::Child);

    #[cfg(unix)]
    impl Shell {
        fn spawn() -> Self {
            use std::os::unix::process::CommandExt as _;
            Self(
                std::process::Command::new("/bin/sh")
                    .args(["-c", "sleep 600; :"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .process_group(0)
                    .spawn()
                    .expect("spawn sh"),
            )
        }

        fn pid(&self) -> u32 {
            self.0.id()
        }
    }

    #[cfg(unix)]
    impl Drop for Shell {
        fn drop(&mut self) {
            if let Ok(group) = libc::pid_t::try_from(self.0.id()) {
                // SAFETY: signals the process group this test created.
                unsafe {
                    libc::kill(-group, libc::SIGKILL);
                }
            }
            let _ = self.0.wait();
        }
    }

    #[cfg(unix)]
    fn commands(host: Option<u32>, max: usize) -> LiveCommands {
        let mut setup = LiveAntiHaltingSetup::new(AntiHaltingConfig::default(), "ses_unit")
            .with_max_commands(max);
        if let Some(host) = host {
            setup = setup.with_agent_host(host);
        }
        LiveCommands::new(setup, Arc::new(AtomicUsize::new(0)))
    }

    #[cfg(unix)]
    fn shell_args() -> Vec<String> {
        args(&["sh", "-c", "sleep 600; :"])
    }

    /// A monitored command whose process disappears without a reported end
    /// (killed by a signal under an untraced parent) is noticed by the next
    /// check and stops being monitored.
    #[cfg(unix)]
    #[test]
    fn test_live_command_without_a_reported_end_is_noticed_gone() {
        let mut live = commands(None, 4);
        let command = Shell::spawn();
        let key = u64::from(command.pid());
        live.started(
            key,
            command.pid(),
            std::process::id(),
            "/bin/sh",
            &shell_args(),
            StartMarks::default(),
        );
        assert_eq!(live.commands.len(), 1);
        live.check();
        assert_eq!(live.commands.len(), 1, "a running command stays monitored");
        drop(command);
        live.check();
        assert_eq!(
            live.commands.len(),
            1,
            "a vanished command first gets a grace period for its end to arrive"
        );
        std::thread::sleep(GONE_GRACE + Duration::from_millis(50));
        live.check();
        assert!(live.commands.is_empty(), "then it is no longer monitored");
    }

    /// The agent's own successful file edits are file writes; failed ones,
    /// reads and commands are not, and an edit is reported once, at its
    /// result.
    #[test]
    fn agent_file_writes_are_successful_file_writing_tool_calls() {
        use crate::session_watchers::SessionEntryType;
        let use_of = |tool: &str, id: &str, args: serde_json::Value| SessionEntryType::ToolUse {
            tool_name: tool.to_string(),
            tool_id: Some(id.to_string()),
            args,
        };
        let result_of = |id: &str, is_error: bool| SessionEntryType::ToolResult {
            tool_id: id.to_string(),
            content: String::new(),
            is_error,
        };
        let mut writes = AgentFileWrites::default();
        assert_eq!(
            writes.observe(&use_of(
                "Write",
                "t1",
                serde_json::json!({"file_path": "/r/a.rs"})
            )),
            None,
            "a tool use is not yet a write"
        );
        assert_eq!(
            writes.observe(&result_of("t1", false)).as_deref(),
            Some("/r/a.rs")
        );
        assert_eq!(
            writes.observe(&result_of("t1", false)),
            None,
            "reported once"
        );

        writes.observe(&use_of(
            "Edit",
            "t2",
            serde_json::json!({"file_path": "/r/b.rs"}),
        ));
        assert_eq!(
            writes.observe(&result_of("t2", true)),
            None,
            "a failed edit wrote nothing"
        );

        writes.observe(&use_of(
            "apply_patch",
            "t3",
            serde_json::json!({"input": "*** Begin Patch\n*** Update File: src/lib.rs\n@@\n"}),
        ));
        assert_eq!(
            writes.observe(&result_of("t3", false)).as_deref(),
            Some("src/lib.rs")
        );

        writes.observe(&use_of(
            "Read",
            "t4",
            serde_json::json!({"file_path": "/r/c.rs"}),
        ));
        writes.observe(&use_of(
            "Bash",
            "t5",
            serde_json::json!({"command": "touch x"}),
        ));
        assert_eq!(
            writes.observe(&result_of("t4", false)),
            None,
            "a read writes nothing"
        );
        assert_eq!(
            writes.observe(&result_of("t5", false)),
            None,
            "a command's writes are its own (the shim's) business"
        );
    }

    #[test]
    fn descriptions_are_quoted_and_bounded() {
        assert_eq!(
            describe("/bin/sh", &args(&["sh", "-c", "sleep 600; :"])),
            "sh -c 'sleep 600; :'"
        );
        let long = "x".repeat(MAX_COMMAND_DESCRIPTION * 2);
        let description = describe("/bin/sh", &args(&["sh", "-c", &long]));
        assert!(description.len() <= MAX_COMMAND_DESCRIPTION + '…'.len_utf8());
        assert_eq!(describe("/usr/bin/true", &[]), "/usr/bin/true");
    }
}
