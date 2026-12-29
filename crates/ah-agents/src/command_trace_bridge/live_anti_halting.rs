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
//! runs Agent Harbor's own `ah agent notifications`, which idles by design. Without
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
//! It **notifies**; it does not terminate. The monitor's [`HangAction::Kill`]
//! recommendation is not acted on — `specs/Agent-Anti-Halting.md` § "Mitigation
//! Actions" terminates a stuck tree only "when termination is configured".
//! How the conclusion reaches the agent is `[anti_halting.process_timeouts]`'s
//! (Agent Notification Channel M11):
//!
//! * **The delivery is resolved per command**, before every check, so the
//!   conclusion records the one in force when it is reached
//!   ([`ProcessTimeouts::resolve`]): `monitor` (one class-1 `stall.concluded`
//!   on the session's queue) or `auto_background` (`StallDelivery::InBand`:
//!   the hung foreground command taken over, `[AH-ANTI-HALT]` in its tool
//!   result). `mode = "auto"` asks the agent's version-pinned capability
//!   record whether the agent can read `ah agent notifications` output while a
//!   foreground command runs, and the command's [`CommandLaunch`] whether it
//!   is one. The record is looked up for the agent **and version the command
//!   itself reports** — Claude Code tags every Bash-tool shell
//!   `AI_AGENT=claude-code_<version>_agent`, the exact version of the binary
//!   running it ([`ReportedAgent`]) — and otherwise for the agent the session
//!   was recorded for ([`LiveAntiHaltingSetup::with_agent_capability`]), whose
//!   version nothing reported: an unverified version, assumed blocked.
//! * **Foreground or background** is what the agent itself reports, in its
//!   native session file, when a tool call returns while the command it
//!   started keeps running ([`AgentBackgroundLaunches`]). Every surveyed agent
//!   backgrounds a command by changing its own state, not the process: Claude
//!   Code's `run_in_background`, its timeout auto-backgrounding and Ctrl+B run
//!   the same shell the same way (stdio to a task output file, detached), and
//!   so do Gemini CLI's `is_background` and Codex's unified exec, which returns
//!   after its yield time with the process still running. Nothing in the
//!   process tree tells them apart, so a command is **foreground** until the
//!   agent says otherwise — the safe default: a foreground command taken for a
//!   background one would leave a blocked agent waiting for a queue line it
//!   cannot read until its tool call returns. (A shell that backgrounds its own
//!   job — `cmd &`, `nohup`, `setsid` — exits at once and stops being
//!   monitored; it is never concluded.) Each agent's wording is read only in
//!   its own results, and Claude Code's only for a command reporting a version
//!   it was verified for ([`AgentBackgroundLaunches`]).
//! * **The in-band takeover ([`LiveCommands::deliver_in_band`]).** A conclusion
//!   resolved to `InBand` is handed to the installed [`CommandTakeover`]
//!   transport, which detaches the hung command from the agent (its tool call
//!   returns exit 119 with the `[AH-ANTI-HALT]` block) and hands back the
//!   surviving tree; the monitor adopts it into its
//!   [`ah_background_proc::BackgroundProcessManager`] and publishes nothing for
//!   the conclusion. When no transport is installed, or it cannot complete the
//!   takeover cleanly, the conclusion is published on the queue as a `monitor`
//!   delivery instead — the safe degradation, so nothing is dropped and the
//!   agent's call never hangs. The recorder installs `ah-command-relay`'s
//!   transport ([`crate::command_trace_bridge::relay_takeover::RelayTakeover`], Agent Notification
//!   Channel M11 phase 2b) for a session whose agent's harness it was
//!   verified against ([`LiveAntiHaltingSetup::takeover_interposition`]); see
//!   [`CommandTakeover`]. The
//!   monitor's tick is also the auto-termination watchdog of the trees it has
//!   taken over (`[anti_halting.interactive_background] timeout`), and session
//!   end terminates the rest.
//! * **While the concluded command stays alive** its monitor reminds about it
//!   on the backoff schedule — each reminder a fresh `process.timeout` line
//!   replacing the standing one — and the command's end retracts whichever
//!   stands.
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
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use ah_command_trace_proto::{Request, UNATTRIBUTED_COMMAND_ID, command_id_for_pid};
// What a command is: the selection shared with the command-trace shim, which
// applies it at spawn time for the takeover transport.
pub use ah_command_trace_proto::command_selection::invokes_shell_command;
use ah_command_trace_proto::command_selection::{env_value, is_agent_harbor_program};

pub(crate) use super::command_placement::StartMarks;
use super::command_placement::{CommandPlacement, Placement, TracedStart};
use ah_command_trace_server::anti_halting::{
    AntiHaltingConfig, AntiHaltingEvent, AntiHaltingMonitor, AntiHaltingTimelineContext,
    BehaviourEventForwarder, BroadcastEventEmitter, CommandLaunch, EventEmitter,
    ForegroundDeliveryCapability, HangAction, LadderEventForwarder, MonitorClock, ProcessTimeouts,
    RecoveryAction, ResolvedDelivery, StallIncident, TestResult,
};
use ah_hang_diag::{HangDiagnosticEngine, StallConclusion, StallDelivery};
use ah_notification_routing::AntiHaltingChannel;
use ah_proc_inspect::{InspectError, ProcessInspector, ProcessState};
use ah_rest_api_contract::SessionEvent as RecordedSessionEvent;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

/// The most commands monitored at once in one session. Agents run a handful
/// concurrently; the bound keeps a runaway fan-out from turning into as many
/// monitors (and diagnoses).
pub const DEFAULT_MAX_LIVE_COMMANDS: usize = 64;

/// The harnesses whose tool-call contract — what a tool call waits for, and
/// what the harness does to the command's process group — the takeover
/// transport (`ah-command-relay`) was verified against, from their sources
/// (`specs/Agent-Anti-Halting.md` § "What each harness waits for"): Claude
/// Code's Bash tool (2.1.272), Codex's unified exec (6b991972c5), Gemini CLI's
/// shell service (0.66.0-nightly), opencode's shell tool (1.19.0) and Goose's
/// developer shell (1.55.0). A session recording another agent runs its
/// commands without the relay.
pub const TAKEOVER_VERIFIED_HARNESSES: &[&str] =
    &["claude_code", "codex", "gemini_cli", "opencode", "goose"];

/// The most command output queued between the shim's connections and the
/// monitor task. Output is a progress signal and the output guard's input,
/// never worth blocking a traced process's `write()` for; past this, chunks
/// are dropped (and the drop is logged once).
const MAX_QUEUED_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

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

/// How much later than a process's `ReportsEnd` its output or file write
/// must be stamped to show that it reports again. The shim stops reporting,
/// reads the clock and then sends the record on a connection of its own, so
/// a chunk written just before can carry a timestamp a little after it and
/// arrive later still: that is a late arrival, not a resumption. A
/// `CommandStart` never ends the state (`specs/Agent-Anti-Halting.md`,
/// "Output unknown").
const LATE_REPORT_TOLERANCE_NS: u64 = 10_000_000;

/// The most standard-output bytes held while deciding whether a command
/// speaks a protocol ([`speaks_protocol`]): its first line.
const MAX_PROTOCOL_PROBE_BYTES: usize = 64 * 1024;

/// `CommandChunk::stream_type` of standard output.
const STDOUT_STREAM: u8 = 0;

/// The most background-launch reports kept while no monitored command matches
/// them yet (the agent's report raced the command's start).
const MAX_PENDING_LAUNCHES: usize = 64;

/// How long a background-launch report waits for its command's start.
const PENDING_LAUNCH_TTL: Duration = Duration::from_secs(120);

/// The seam the live monitor drives to perform an `auto_background` takeover.
///
/// A conclusion resolved to [`StallDelivery::InBand`] means the hung foreground
/// command must be **detached from the agent** — its tool call completed with
/// the synthetic exit code 119 and the `[AH-ANTI-HALT]` block as its output —
/// while the process tree keeps running on a recorder-owned terminal
/// (`specs/Agent-Anti-Halting.md` § "Interactive Process Background
/// Management"). The detachment is performed by whoever owns the agent's I/O
/// for the command (the passthrough recorder / the command-trace shim); the
/// monitor drives it through this trait and then adopts the surviving tree
/// into its [`BackgroundProcessManager`], so snapshot / send-keys / kill work.
///
/// **The production transport** is `ah-command-relay`'s
/// ([`crate::command_trace_bridge::relay_takeover::RelayTakeover`], Agent Notification Channel M11
/// phase 2b): the command-trace shim runs every command the agent starts
/// under a relay, whose keeper runs the command in a session of its own on
/// descriptors it relays to the agent's, so that at a takeover it can hand
/// them to the recorder while the relay returns the block with exit 119
/// (`specs/Agent-Anti-Halting.md` § "Interactive Process Background
/// Management" → "Implementation", with what each surveyed harness waits for).
/// The recorder installs it with [`LiveAntiHaltingSetup::with_takeover`];
/// without one (no relay binary, an agent whose harness the transport was not
/// verified against, monitor mode), [`LiveCommands::deliver_in_band`]
/// degrades every in-band conclusion to `monitor` delivery on the queue — the
/// agent's call is never left hanging and the process is never left
/// half-detached.
///
/// # Contract
///
/// * The monitor calls [`Self::take_over`] only after the session's
///   [`BackgroundProcessManager`] has confirmed it will accept the tree
///   (`[anti_halting.interactive_background]` enabled, below
///   `max_concurrent`), so a successful detach is never followed by a refusal
///   that would leave the tree unowned.
/// * `Ok` means the agent's tool call **has completed** with
///   [`ah_background_proc::SYNTHETIC_EXIT_CODE`] and the rendered block, the
///   command is running detached from the agent, and
///   [`TakeoverRequest::reserve`] was called and accepted — so the monitor
///   already owns the tree (snapshot / send-keys / kill, auto-termination,
///   session-end teardown).
/// * `Err` means nothing reached the agent and the command is still the
///   agent's foreground command, untouched; the monitor degrades to queue
///   delivery. A transport must never return `Err` after it has started
///   detaching.
pub trait CommandTakeover: Send + Sync {
    /// Detach the command named by `request` from the agent, returning the
    /// surviving tree to adopt, or an error when the takeover cannot be
    /// completed cleanly (the caller then degrades to queue delivery, never
    /// leaving the agent's call hanging). See the trait's contract.
    fn take_over(&self, request: TakeoverRequest<'_>) -> Result<(), TakeoverUnavailable>;

    /// The exits of commands this transport took over, reported since the
    /// last call, as `(root pid, raw wait status)`: the transport's keeper
    /// reaps each one, so only it has the status. The monitor records them
    /// with the session's manager on its next tick, so a command that ends
    /// while with a person is reported with its real exit
    /// (`specs/Agent-Anti-Halting.md` § "Handing a command to a person").
    /// A transport that cannot report exits reports none.
    fn taken_over_exits(&self) -> Vec<(u32, i32)> {
        Vec::new()
    }
}

/// What the monitor asks a [`CommandTakeover`] to detach.
pub struct TakeoverRequest<'a> {
    /// The command-trace id (the root process's id) of the command.
    pub command_id: &'a str,
    /// The command's root pid.
    pub pid: u32,
    /// The rendered `[AH-ANTI-HALT]` block the transport returns to the agent
    /// as the command's tool output.
    pub block: &'a ah_background_proc::AntiHaltBlock,
    /// **Reserve ownership of the surviving tree**, with the terminal the
    /// transport built for it: called with the root's pid, its start as the
    /// transport pinned it while it knew the process to be the command
    /// ([`ah_background_proc::host_process`]), and the terminal. A pid that
    /// names another process by then is refused, and nothing of it is
    /// frozen, moved or adopted.
    ///
    /// The transport must call this **after** it has the command's I/O but
    /// **before** anything reaches the agent, and must abandon the takeover
    /// (leaving the command exactly as it was) when it returns `Err`. That
    /// ordering is what makes the monitor's "never half-detached" guarantee
    /// hold: by the time the agent's call is released, the monitor already
    /// holds the tree's containment handle, so adopting it cannot fail and no
    /// detached command can end up in no manager.
    #[cfg(unix)]
    pub reserve: &'a mut dyn FnMut(
        u32,
        u64,
        Option<ah_background_proc::TerminalSession>,
    ) -> Result<(), String>,
}

impl std::fmt::Debug for TakeoverRequest<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TakeoverRequest")
            .field("command_id", &self.command_id)
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

/// The takeover could not be completed; the monitor degrades to queue delivery.
#[derive(Debug, thiserror::Error)]
#[error("the auto_background takeover could not be completed: {0}")]
pub struct TakeoverUnavailable(pub String);

/// Everything a bridge needs to monitor a session's live commands.
///
/// The configuration is resolved by whoever owns the session — the recorder
/// (`ah agent record`), with the session's identity, organization and daemon
/// database resolved the way `ah agent notifications` resolves them — and handed to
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
    agent_capability: ForegroundDeliveryCapability,
    clock: Option<Arc<dyn MonitorClock>>,
    takeover: Option<Arc<dyn CommandTakeover>>,
    takeover_harness: Option<&'static str>,
    /// Where the monitor publishes its open stall incidents, for a reader in
    /// the same process ([`OpenStallIncidents`]).
    open_incidents: OpenStallIncidents,
    /// Whether to project detailed [`AntiHaltingEvent`] records onto
    /// [`RecordedSessionEvent::AntiHalting`] timeline events on `session_events`
    /// (enabled in production recorders for the Task Details session feed).
    timeline_events: bool,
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
            .field("agent_capability", &self.agent_capability)
            .field("clock", &self.clock)
            .field("takeover", &self.takeover.is_some())
            .field("takeover_harness", &self.takeover_harness)
            .field("open_incidents", &self.open_incidents.snapshot().len())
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
            agent_capability: ForegroundDeliveryCapability::unknown_agent(
                "the recorded agent was not named to the monitor, so no capability record \
                 applies",
            ),
            clock: None,
            takeover: None,
            takeover_harness: None,
            open_incidents: OpenStallIncidents::default(),
            timeline_events: false,
        }
    }

    /// Enable or disable projecting detailed anti-halting diagnostic,
    /// recovery, and interactive-backgrounding events onto
    /// [`RecordedSessionEvent::AntiHalting`] on the `session_events` sink.
    #[must_use]
    pub fn with_timeline_events(mut self, enabled: bool) -> Self {
        self.timeline_events = enabled;
        self
    }

    /// The monitor's open stall incidents, readable while it runs.
    ///
    /// Held by whoever owns the session (the recorder), so a session-silence
    /// incident can link to a hang the monitor already diagnosed instead of
    /// raising a second alarm for it (`specs/Halt-Discovery.md` § "Session
    /// silence detection").
    #[must_use]
    pub fn open_incidents(&self) -> OpenStallIncidents {
        self.open_incidents.clone()
    }

    /// Install the [`CommandTakeover`] transport the monitor drives for an
    /// `auto_background` conclusion. Without one, in-band conclusions degrade
    /// to `monitor` delivery on the queue.
    #[must_use]
    pub fn with_takeover(mut self, takeover: Arc<dyn CommandTakeover>) -> Self {
        self.takeover = Some(takeover);
        self
    }

    /// The recorded agent runs its commands through `harness`, one whose
    /// tool-call contract the takeover transport was verified against
    /// ([`TAKEOVER_VERIFIED_HARNESSES`]; `specs/Agent-Anti-Halting.md` § "What
    /// each harness waits for"). Without one the session's commands are never
    /// interposed on ([`Self::takeover_interposition`]).
    #[must_use]
    pub fn with_takeover_harness(mut self, harness: Option<&'static str>) -> Self {
        self.takeover_harness = harness;
        self
    }

    /// Whether the recorder should interpose the takeover transport on the
    /// session's commands — the harness it was verified against, or why not:
    /// a session whose stalls are always delivered on the queue
    /// (`[anti_halting.process_timeouts] mode = "monitor"`), or never taken
    /// over (`[anti_halting.interactive_background] enabled = false`), or an
    /// agent whose harness the transport was not verified against (Copilot
    /// CLI, Cursor, an unnamed agent, …), runs its commands exactly as without
    /// Agent Harbor, with no relay between the agent and them. Under
    /// `mode = "auto"` the delivery is resolved per command at its
    /// conclusion; a command it resolves to `monitor` for (one the agent
    /// backgrounded, an agent acting on `ah agent notifications` output) is relayed
    /// but never taken over.
    ///
    /// # Errors
    ///
    /// Why the session's commands are not interposed on.
    pub fn takeover_interposition(&self) -> Result<&'static str, String> {
        if !cfg!(unix) {
            return Err("the takeover transport is Unix-only".into());
        }
        if self.config.process_timeouts.mode
            == ah_command_trace_server::anti_halting::ProcessTimeoutMode::Monitor
        {
            return Err(
                "[anti_halting.process_timeouts] mode = \"monitor\": stalls are delivered on the \
                 queue"
                    .into(),
            );
        }
        if !self.config.interactive_background.enabled {
            return Err("[anti_halting.interactive_background] enabled = false".into());
        }
        self.takeover_harness.ok_or_else(|| {
            "the recorded agent's harness is not one the takeover transport was verified against"
                .into()
        })
    }

    /// Resolve `[anti_halting.process_timeouts] mode = "auto"` for a command
    /// that does not report its agent itself against `capability`: what the
    /// version-pinned capability record of the agent the session is recorded
    /// for says about a foreground command
    /// (`NotificationCapability::foreground_delivery`). Without one, the agent
    /// is unknown: like an agent with no verified stream tool, it is assumed
    /// to be blocked by a foreground command.
    #[must_use]
    pub fn with_agent_capability(mut self, capability: ForegroundDeliveryCapability) -> Self {
        self.agent_capability = capability;
        self
    }

    /// The capability `mode = "auto"` resolves a command that reports no
    /// agent of its own against.
    #[must_use]
    pub fn agent_capability(&self) -> &ForegroundDeliveryCapability {
        &self.agent_capability
    }

    /// Run the monitors' reminder schedules on `clock` instead of real time.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn MonitorClock>) -> Self {
        self.clock = Some(clock);
        self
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

    /// The session id and recorded-event sender this setup records with, for
    /// another observer of the same session's commands that records session
    /// events too (the bridge's badge attribution,
    /// [`super::CommandTraceBridgeConfig::with_badge_attribution`]). `None`
    /// when the setup records no session events.
    #[must_use]
    pub fn session_event_sink(
        &self,
    ) -> Option<(String, mpsc::UnboundedSender<RecordedSessionEvent>)> {
        self.session_events.clone().map(|events| (self.session_id.clone(), events))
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
        /// `CommandChunk::timestamp_ns`.
        timestamp_ns: u64,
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
        /// `FileWrite::timestamp_ns`; `None` for a write another source
        /// reported ([`LiveAntiHaltingInput::record_file_write`]).
        timestamp_ns: Option<u64>,
    },
    /// A traced process's reports stopped while it goes on
    /// (`ReportsEnd`): its command's output is unknown until it reports
    /// again ([`LiveCommands::reports_ended`]).
    ReportsEnd {
        command_id: u64,
        pid: u32,
        ppid: u32,
        /// The image that stopped reporting (`ReportsEnd::executable`).
        executable: String,
        /// `ReportsEnd::timestamp_ns`.
        timestamp_ns: u64,
    },
    /// The agent reported that a command it started keeps running after the
    /// tool call that started it returned.
    BackgroundLaunch(BackgroundLaunch),
    /// Something the agent itself did, read from its native session file by
    /// the recorder's session watcher: the session's behavioural detectors'
    /// input ([`AgentActivity`]).
    Activity(AgentActivity),
    /// An `ah agent pty-snapshot|send-keys|kill|list-background` in another
    /// process asked the session's background manager to do something. The
    /// answer goes back on the reply channel, which the endpoint's
    /// connection thread is blocked on.
    #[cfg(unix)]
    Control(
        ah_background_proc::ControlOp,
        std::sync::mpsc::Sender<ah_background_proc::ControlAnswer>,
    ),
    /// A watch of a taken-over command's terminal (the inbox card's PTY
    /// stream, through the control endpoint's `watch_terminal`): the watch
    /// goes back on the reply channel, and the endpoint's connection thread
    /// streams it from there, so the monitor task is not held.
    #[cfg(unix)]
    Watch(
        String,
        std::sync::mpsc::Sender<
            Result<ah_background_proc::TerminalWatch, Box<ah_background_proc::ControlAnswer>>,
        >,
    ),
    /// The recorded agent has exited: terminate every taken-over command now
    /// ([`LiveAntiHaltingInput::end_taken_over`]), and answer once their
    /// hand-over items are closed. The monitor keeps running until
    /// [`Self::Shutdown`].
    EndTakenOver(oneshot::Sender<()>),
    Shutdown(Option<oneshot::Sender<()>>),
}

/// Something the **agent** did, as its own native session file reports it.
///
/// The behavioural detectors watch the agent rather than a process, and the
/// process tree shows almost nothing of what the agent does: a tool call that
/// reads a file, a model turn that produces only thinking, a human typing a
/// new instruction — none of them start a process. The one place they are
/// visible is the agent's native session file, which the recorder already
/// watches for its own event fusion
/// ([`crate::session_watchers`]); [`AgentActivityReader`] turns its entries
/// into these.
///
/// Covered for the nine agents that have a recorder session watcher
/// (`ah_agents::session_watchers::agent_has_recorder_session_watcher`): Claude
/// Code, Codex, Goose, opencode, Grok, Gemini CLI, Qwen Code, Copilot CLI and
/// AntiGravity — ACP sessions among them, because the watcher reads the
/// agent's file whatever transport drives the agent. For any other agent the
/// detectors still see the **commands** the shim reports (so a command loop is
/// detected) and nothing else, which is stated in
/// `specs/Agent-Anti-Halting.md` § "Agent Loop Detector".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentActivity {
    /// The agent made a tool call. One model round trip, which is what the
    /// thinking-stall detector counts for `analysis_paralysis` ("API calls
    /// but no file changes").
    ToolCall,
    /// The agent read a file (a successful read-tool call), with the path it
    /// read.
    FileRead(String),
    /// The agent ran a command through its own command tool (Claude Code's
    /// `Bash`, Gemini CLI's `run_shell_command`, …: [`command_run`]), with
    /// the command string it gave the tool.
    ///
    /// The command-trace shim reports the same run when it can see it, but
    /// it cannot always: on macOS Claude Code's binary is signed with the
    /// hardened runtime and dyld never loads the shim into it, and an agent
    /// whose commands run in a namespace or on another host is out of its
    /// reach too. A command run is meaningful progress for the
    /// thinking-stall detector whichever source saw it; the loop detector
    /// keeps counting the shim's reports alone, so one run is never counted
    /// twice as a repeat.
    CommandRun(String),
    /// A human sent the agent a new instruction: a fresh start for both
    /// detectors.
    UserTurn,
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
        if let Request::CommandChunk(chunk) = request {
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
        }
        let Some(input) = LiveInput::of_request(request) else {
            return;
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
            timestamp_ns: None,
        });
    }

    /// Report that the agent left a command running in the background (the
    /// recorder's native session watcher sees it in the agent's tool results,
    /// [`AgentBackgroundLaunches`]): no foreground tool call waits on it any
    /// more, so its stall is delivered on the queue.
    pub fn record_background_launch(&self, launch: BackgroundLaunch) {
        let _ = self.sender.send(LiveInput::BackgroundLaunch(launch));
    }

    /// Report something the agent itself did, read from its native session
    /// file by the recorder's session watcher ([`AgentActivityReader`]): the
    /// session's loop and thinking-stall detectors' input.
    pub fn record_agent_activity(&self, activity: AgentActivity) {
        let _ = self.sender.send(LiveInput::Activity(activity));
    }

    /// Terminate every command the session took over (`auto_background`),
    /// as session end does, without stopping the monitor, and return once
    /// that is done.
    ///
    /// For an owner whose recording closes before it stops the monitor (the
    /// headless passthrough recorder): a command still **with a person**
    /// closes its hand-over item when it is terminated, and the
    /// `command_returned` `killed` that says so is sent to the session's
    /// event sink before this returns, so the owner can record it while the
    /// recording is still open (`specs/Agent-Anti-Halting.md` § "Handing a
    /// command to a person"). Session end's own termination
    /// ([`LiveAntiHalting::shutdown`]) then finds nothing left. Bounded: a
    /// monitor that does not answer within the drain timeout is not waited
    /// for.
    pub async fn end_taken_over(&self) {
        let (done, finished) = oneshot::channel();
        if self.sender.send(LiveInput::EndTakenOver(done)).is_ok() {
            let _ = tokio::time::timeout(CHANNEL_DRAIN_TIMEOUT * 2, finished).await;
        }
    }
}

impl LiveInput {
    /// The monitor's input for one command-trace request, or `None` for a
    /// request it does not take. A chunk's queue accounting is the
    /// caller's ([`LiveAntiHaltingInput::observe`]).
    fn of_request(request: &Request) -> Option<Self> {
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
            Request::CommandChunk(chunk) => LiveInput::Output {
                command_id: chunk.command_id,
                stream: chunk.stream_type,
                data: chunk.data.clone(),
                timestamp_ns: chunk.timestamp_ns,
            },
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
                timestamp_ns: Some(write.timestamp_ns),
            },
            Request::ReportsEnd(end) => LiveInput::ReportsEnd {
                command_id: end.command_id,
                pid: end.pid,
                ppid: end.ppid,
                executable: String::from_utf8_lossy(&end.executable).into_owned(),
                timestamp_ns: end.timestamp_ns,
            },
            Request::Handshake(_)
            | Request::AllowlistInsert(_)
            | Request::AllowlistMatchConsume(_)
            | Request::ExecCheck(_)
            | Request::ExecCheckWithEnvironment(_) => return None,
        };
        Some(input)
    }
}

/// The running monitor task for one session's live commands.
pub struct LiveAntiHalting {
    input: LiveAntiHaltingInput,
    task: Option<tokio::task::JoinHandle<()>>,
    /// The session's background-process control endpoint
    /// (`<state base>/run/background/<session_id>.sock`, the state root
    /// [`ah_domain_types::ah_state_base_dir`] resolves — `~/Library/Application
    /// Support/agent-harbor` on macOS), which the
    /// `ah agent pty-snapshot|send-keys|kill|list-background` the
    /// `[AH-ANTI-HALT]` block advertises connect to. Dropped with the
    /// monitor, so a session that has ended leaves no socket behind.
    #[cfg(unix)]
    _control: Option<ah_background_proc::ControlEndpoint>,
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
        #[cfg(unix)]
        let control = bind_control_endpoint(&setup.session_id, &input);
        let commands = LiveCommands::new(setup, queued_output);
        let task = tokio::spawn(commands.run(receiver));
        Some(Self {
            input,
            task: Some(task),
            #[cfg(unix)]
            _control: control,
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

    /// See [`LiveAntiHaltingInput::record_background_launch`].
    pub fn record_background_launch(&self, launch: BackgroundLaunch) {
        self.input.record_background_launch(launch);
    }

    /// See [`LiveAntiHaltingInput::record_agent_activity`].
    pub fn record_agent_activity(&self, activity: AgentActivity) {
        self.input.record_agent_activity(activity);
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

/// Bind the session's background-process control endpoint, so the commands
/// the `[AH-ANTI-HALT]` block names work from any `ah` process of this user.
///
/// Best effort: a session with no endpoint still takes commands over and
/// still terminates them, but the agent cannot drive them, so a failure is
/// reported at `warn` rather than hidden. A session id that cannot name a
/// socket (an empty one, one with a path separator) gets none, silently —
/// such a recording has no stable identity to publish under anyway.
#[cfg(unix)]
fn bind_control_endpoint(
    session_id: &str,
    input: &LiveAntiHaltingInput,
) -> Option<ah_background_proc::ControlEndpoint> {
    let handler = Arc::new(ControlBridge {
        input: input.clone(),
    });
    match ah_background_proc::ControlEndpoint::bind(session_id, handler) {
        Ok(endpoint) => Some(endpoint),
        Err(error) => {
            warn!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id,
                "the session's background-process control socket could not be bound \
                 ({error}); a command taken over in this session can still be inspected in \
                 its logs and is still terminated at session end, but `ah agent \
                 pty-snapshot|send-keys|kill` will not reach it"
            );
            None
        }
    }
}

/// The control endpoint's handler: it hands each operation to the monitor
/// task, which owns the [`BackgroundProcessManager`], and waits for the
/// answer.
///
/// The endpoint serves each connection on a thread of its own, so blocking
/// here blocks that one connection and nothing else. The wait is bounded, so
/// a monitor task wedged in a diagnosis answers "the recorder did not
/// answer" rather than leaving the agent's command hanging.
#[cfg(unix)]
struct ControlBridge {
    input: LiveAntiHaltingInput,
}

#[cfg(unix)]
impl ah_background_proc::BackgroundControl for ControlBridge {
    fn answer(&self, op: ah_background_proc::ControlOp) -> ah_background_proc::ControlAnswer {
        let (reply, answer) = std::sync::mpsc::channel();
        if self.input.sender.send(LiveInput::Control(op, reply)).is_err() {
            return ah_background_proc::ControlAnswer::Refused {
                message: "this session's anti-halting monitor has stopped; its background \
                          processes were terminated with it"
                    .to_string(),
            };
        }
        match answer.recv_timeout(CONTROL_ANSWER_TIMEOUT) {
            Ok(answer) => answer,
            Err(_) => ah_background_proc::ControlAnswer::Refused {
                message: format!(
                    "this session's anti-halting monitor did not answer within {}s",
                    CONTROL_ANSWER_TIMEOUT.as_secs()
                ),
            },
        }
    }

    fn watch(
        &self,
        id: String,
    ) -> Result<ah_background_proc::TerminalWatch, Box<ah_background_proc::ControlAnswer>> {
        let (reply, watch) = std::sync::mpsc::channel();
        if self.input.sender.send(LiveInput::Watch(id, reply)).is_err() {
            return Err(Box::new(ah_background_proc::ControlAnswer::Refused {
                message: "this session's anti-halting monitor has stopped; its background \
                          processes were terminated with it"
                    .to_string(),
            }));
        }
        match watch.recv_timeout(CONTROL_ANSWER_TIMEOUT) {
            Ok(watch) => watch,
            Err(_) => Err(Box::new(ah_background_proc::ControlAnswer::Refused {
                message: format!(
                    "this session's anti-halting monitor did not answer within {}s",
                    CONTROL_ANSWER_TIMEOUT.as_secs()
                ),
            })),
        }
    }
}

/// How long the control endpoint waits for the monitor task to answer. Long
/// enough for a sampling tick that is running a diagnosis, short enough that
/// a wedged monitor does not hold the agent's command open.
#[cfg(unix)]
const CONTROL_ANSWER_TIMEOUT: Duration = Duration::from_secs(15);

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

/// Forwards monitor events to [`LiveCommands`] so it can enrich and project
/// them onto [`RecordedSessionEvent::AntiHalting`] for the session timeline.
struct TimelineTap(mpsc::UnboundedSender<AntiHaltingEvent>);

impl EventEmitter for TimelineTap {
    fn emit(&self, event: AntiHaltingEvent) {
        let _ = self.0.send(event);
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
    /// When a check first found the process gone ([`GONE_GRACE`]).
    gone_since: Option<Instant>,
    /// The command tree's first standard-output bytes, until it is decided
    /// whether the command speaks a protocol ([`speaks_protocol`]); `None`
    /// once decided.
    stdout_probe: Option<Vec<u8>>,
    /// The process's exit, observed where the shim reports no end
    /// (Windows); `None` elsewhere.
    exit_watch: Option<exit_watch::ExitWatch>,
    /// The command's latest argument vector (a later report re-describes an
    /// `exec`), for matching what the agent reports about it.
    args: Vec<String>,
    /// Whether a foreground tool call waits on it, as far as the agent said.
    launch: CommandLaunch,
    /// The agent and version the command itself reported, when it did.
    reported_agent: Option<ReportedAgent>,
    /// What the capability record says for them.
    capability: Option<ForegroundDeliveryCapability>,
    /// The delivery resolved for it at the last check.
    delivery: Option<ResolvedDelivery>,
}

/// The agent — and its version — a command's own environment says started it:
/// what `[anti_halting.process_timeouts] mode = "auto"` looks the capability
/// record up for (`specs/Agent-Anti-Halting.md` § "Process Timeout Delivery
/// and Periodic Backoff": the agent "and reported version").
///
/// Claude Code tags every shell of its Bash tool
/// `AI_AGENT=claude-code_<version>_agent`, its version with dashes for dots
/// (`claude-code_2-1-272_agent`; the `Dqn` tag builder in the 2.1.272
/// bundle) — the exact version of the binary that runs the command, which no
/// probe of the agent on `PATH` can promise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportedAgent {
    /// The capability record's agent key (`claude_code`).
    pub agent: &'static str,
    /// The version, dotted (`2.1.272`).
    pub version: String,
}

impl ReportedAgent {
    /// What `env` reports, if anything.
    pub(crate) fn from_env(env: &[Vec<u8>]) -> Option<Self> {
        let tag = std::str::from_utf8(env_value(env, "AI_AGENT")?).ok()?;
        let dashed = tag.strip_prefix("claude-code_")?.rsplit_once('_')?.0;
        let mut parts = dashed.split('-');
        let release: Vec<&str> = parts.by_ref().take(3).collect();
        if release.len() != 3
            || release
                .iter()
                .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        let mut version = release.join(".");
        let pre_release: Vec<&str> = parts.collect();
        if !pre_release.is_empty() {
            version.push('-');
            version.push_str(&pre_release.join("."));
        }
        Some(Self {
            agent: "claude_code",
            version,
        })
    }

    /// What the agent's capability record says about a foreground command at
    /// this version.
    fn foreground_delivery(&self) -> ForegroundDeliveryCapability {
        crate::notification_capability::notification_capability_for_key(
            self.agent,
            Some(&self.version),
        )
        .foreground_delivery()
    }

    /// Whether the agent's report that it left this command running in the
    /// background ([`BackgroundLaunch::OutputFile`]) is trusted: Claude Code at
    /// a version its wording was verified for
    /// ([`CLAUDE_CODE_BACKGROUND_REPORTS`]). Like a capability record, an
    /// unverified version is not read — its command stays foreground.
    fn background_reports_verified(&self) -> bool {
        let (first, last) = CLAUDE_CODE_BACKGROUND_REPORTS;
        self.agent == "claude_code"
            && ah_domain_types::agent_version::parse_agent_version(&self.version).is_some_and(
                |version| {
                    ah_domain_types::agent_version::check_version_in_range(&version, first, last)
                        .is_ok()
                },
            )
    }
}

/// The Claude Code versions whose Bash tool was read to report a command it
/// left running in the background as "… Output is being written to: <path>"
/// — every way one gets there (`run_in_background`, the timeout's
/// auto-backgrounding, Ctrl+B, a message arriving mid-command, and from
/// 2.1.311 a background sub-agent's foreground-command cap, "… after running
/// for <n>s. Output is being written to: <path>.") — with the shell's standard
/// output pointed at that file: the 2.1.272 bundle, the wording present in the
/// 2.1.140 and 2.1.300 builds, and every build 2.1.300..=2.1.312 (2.1.312 is
/// the dev shell's pin since 2d43bf72). The real 2.1.300 and 2.1.312 binaries,
/// run offline against the llm-api-proxy scenario server, were observed to
/// report a `run_in_background` command and one auto-backgrounded at its
/// timeout this way, each command's descriptor 1 being the reported file and
/// its `AI_AGENT` tag `claude-code_<version>_agent`. Extended to 2.1.322, the
/// dev shell's pin since cffd334524: the installed
/// 2.1.312, 2.1.314, 2.1.316 and 2.1.322 builds carry the same templates for
/// every way above, and a real 2.1.322 reported a `run_in_background` command
/// and one it backgrounded at its 120 s timeout this way, with its `AI_AGENT`
/// tag `claude-code_2-1-322_agent` and, under the takeover transport, the file
/// as its relay's standard output ([`standard_output_reaches`]); the builds
/// between those four are taken to carry it too. A command reporting another
/// version is not matched against such a report.
const CLAUDE_CODE_BACKGROUND_REPORTS: (&str, &str) = ("2.1.140", "2.1.322");

/// One of the Anti-Halting Monitor's currently open stall incidents, as
/// anyone outside the monitor task sees it ([`OpenStallIncidents`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenStallIncident {
    /// The incident's `intervention_id`, which the AHR event that eventually
    /// confirms it carries too.
    pub intervention_id: String,
    /// What the stalled command was found blocked on
    /// ([`ah_command_trace_server::anti_halting::stall_type_for`]).
    pub stall_type: String,
}

/// The monitor's open stall incidents, readable from outside its task.
///
/// The registry itself lives inside the monitor task and is reachable only
/// through its input channel, which is one-way. This is a snapshot the task
/// republishes whenever the registry changes, so another part of the same
/// process can ask "does an open incident explain what I am seeing?" without
/// a round trip — which is what a session-silence incident does before it
/// raises a second alarm for a hang the monitor already diagnosed
/// (`specs/Halt-Discovery.md` § "Session silence detection").
///
/// Empty when no monitor runs at all (`[anti_halting] enabled = false`, or
/// `--no-monitoring`), which reads as "nothing explains it".
#[derive(Debug, Clone, Default)]
pub struct OpenStallIncidents(Arc<std::sync::Mutex<Vec<OpenStallIncident>>>);

impl OpenStallIncidents {
    /// The incidents open right now, oldest first.
    #[must_use]
    pub fn snapshot(&self) -> Vec<OpenStallIncident> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// The most recently opened incident, if any: the one most likely to
    /// explain what is happening now.
    #[must_use]
    pub fn latest(&self) -> Option<OpenStallIncident> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).last().cloned()
    }

    /// Replace the published snapshot. The monitor task's own call; a test
    /// that needs a reader to see an open incident without running a monitor
    /// uses it to stand in for one.
    pub fn publish(&self, incidents: Vec<OpenStallIncident>) {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = incidents;
    }
}

/// A concluded stall waiting for the session to show progress.
struct OpenIncident {
    incident: StallIncident,
    stalled: u64,
    /// The commands already running when the stall was concluded: their
    /// normal end is not the intervention working.
    preexisting: HashSet<u64>,
}

/// Populate bounded timeline evidence fields from a persisted, already-redacted
/// [`ah_hang_diag::HangEvidenceBundle`] JSON file. Failures are ignored so
/// timeline enrichment never blocks or panics the monitor path.
fn populate_evidence_from_bundle(path: &Path, ctx: &mut AntiHaltingTimelineContext) {
    const MAX_BUNDLE_BYTES: u64 = 512 * 1024;
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() > MAX_BUNDLE_BYTES {
        return;
    }
    let Ok(raw) = std::fs::read(path) else {
        return;
    };
    let Ok(bundle) = serde_json::from_slice::<ah_hang_diag::HangEvidenceBundle>(&raw) else {
        return;
    };
    if ctx.command.is_empty() {
        if let Some(cmd) = bundle.command.as_deref().filter(|s| !s.is_empty()) {
            ctx.command = cmd.to_string();
        }
    }
    ctx.confidence_bps =
        (bundle.classification.confidence.clamp(0.0, 1.0) * 10_000.0).round() as u16;
    ctx.diagnostic_level = format!("{:?}", bundle.diagnostic_level);
    let stdout_tail: Vec<String> = match bundle.output_sample.as_ref() {
        Some(sample) if !sample.tail.is_empty() => {
            sample.tail.iter().rev().take(12).rev().cloned().collect()
        }
        Some(sample) => sample.head.iter().rev().take(12).rev().cloned().collect(),
        None => Vec::new(),
    };
    let process_tree: Vec<String> = bundle
        .process_tree
        .iter()
        .take(16)
        .map(|p| {
            let cmd = if p.cmdline.is_empty() {
                p.name().to_string()
            } else {
                p.cmdline.join(" ")
            };
            format!("PID {} (ppid {}): {:?} — {}", p.pid, p.ppid, p.state, cmd)
        })
        .collect();
    let blocked_state = bundle.classification.evidence.join("; ");
    let levels: Vec<String> = bundle
        .levels
        .iter()
        .map(|l| format!("{:?}: {} ({}ms)", l.level, l.outcome, l.elapsed_ms))
        .collect();
    let evidence = serde_json::json!({
        "diagnosisId": bundle.diagnosis_id,
        "bundlePath": path.display().to_string(),
        "degraded": bundle.degraded,
        "blockedState": blocked_state,
        "stdoutTail": stdout_tail,
        "processTree": process_tree,
        "levels": levels,
    });
    if let Ok(json) = serde_json::to_string(&evidence) {
        ctx.evidence_json = json;
    }
}

/// The session event a hand-over transition of the session's background
/// manager is recorded as (ICH1 D0, `specs/Agent-Anti-Halting.md` §
/// "Handing a command to a person"): `HandedOver` opens the inbox item
/// (`command_handed_to_person`, `ts` its `enteredAt`); `HandedBack` and
/// `Ended` close it (`command_returned`).
#[cfg(unix)]
fn handover_session_event(
    transition: ah_background_proc::HandoverTransition,
) -> RecordedSessionEvent {
    use ah_background_proc::HandoverTransition;
    use ah_rest_api_contract::{CommandReturnOutcome, HandedOverCommandFields};
    match transition {
        HandoverTransition::HandedOver { item } => RecordedSessionEvent::command_handed_to_person(
            &item.session_id,
            HandedOverCommandFields {
                id: &item.command_id,
                command_line: &item.command_line,
                classification: item.classification.as_deref().unwrap_or_default(),
                reason: &item.reason,
                last_output: &item.last_output,
            },
            item.handed_over_at_ms,
        ),
        HandoverTransition::HandedBack {
            item,
            last_output,
            at_ms,
        } => RecordedSessionEvent::command_returned(
            &item.command_id,
            CommandReturnOutcome::HandedBack,
            None,
            &last_output,
            at_ms,
        ),
        HandoverTransition::Ended {
            item,
            exit,
            terminated,
            last_output,
            at_ms,
        } => RecordedSessionEvent::command_returned(
            &item.command_id,
            if terminated {
                CommandReturnOutcome::Killed
            } else {
                CommandReturnOutcome::Exited
            },
            // The agreed event carries an exit code only; a signal death is
            // `exited` without one, and the monitor line names the signal.
            exit.and_then(ah_background_proc::CommandExit::code),
            &last_output,
            at_ms,
        ),
    }
}

/// The `command.returned` monitor line a hand-over transition publishes
/// (ICH1 D5, `specs/Agent-Anti-Halting.md` § "Handing a command to a person",
/// "The monitor event"): one for each return from a person — `HandedBack` and
/// `Ended` — and none for `HandedOver`, which the agent did itself (or the
/// block told it the fallback would).
#[cfg(unix)]
fn command_return_of(
    transition: &ah_background_proc::HandoverTransition,
) -> Option<ah_notification_routing::CommandReturn> {
    use ah_background_proc::{CommandExit, HandoverTransition};
    use ah_notification_routing::{CommandReturn, ReturnedHow};
    let (item, how, last_output) = match transition {
        HandoverTransition::HandedOver { .. } => return None,
        HandoverTransition::HandedBack {
            item, last_output, ..
        } => (item, ReturnedHow::HandedBack, last_output),
        HandoverTransition::Ended {
            item,
            exit,
            terminated,
            last_output,
            ..
        } => {
            let how = match (terminated, exit) {
                (true, _) => ReturnedHow::Terminated,
                (false, Some(CommandExit::Code(code))) => ReturnedHow::Exited(*code),
                (false, Some(signalled @ CommandExit::Signal(signal))) => ReturnedHow::Signalled {
                    signal: *signal,
                    name: signalled.signal_name().map(str::to_string),
                },
                (false, None) => ReturnedHow::EndedUnknown,
            };
            (item, how, last_output)
        }
    };
    Some(CommandReturn {
        command_id: item.command_id.clone(),
        handed_over_at_ms: item.handed_over_at_ms,
        how,
        last_output: last_output.clone(),
    })
}

/// Where the session's background manager hands each command's return from
/// a person for the `command.returned` line ([`command_return_of`]): shared
/// with the manager's hand-over observer, and emptied at session end so the
/// publishing task sees its last sender go and drains.
type CommandReturnSender =
    Arc<std::sync::Mutex<Option<mpsc::UnboundedSender<ah_notification_routing::CommandReturn>>>>;

/// A traced process whose reports stopped while it goes on (`ReportsEnd`),
/// or that shares that silence (its child, or a parent it may share memory
/// with): what it prints and writes is no longer seen, so the output of the
/// command it belongs to is unknown (`specs/Agent-Anti-Halting.md`, "Output
/// unknown").
#[derive(Debug, Clone, Copy)]
struct SilentProcess {
    /// The monitored command it belongs to, once placed: resolved by the
    /// refresh that follows its record, or the first later one that can
    /// place it, and kept, so that its parent exiting later does not take
    /// the state away ([`LiveCommands::refresh_output_unknown`]).
    command: Option<u64>,
    /// The process as its reports named it: placed by the command it belongs
    /// to ([`LiveCommands::attribute`]).
    command_id: u64,
    /// Its parent, which places a child forked without an exec that never
    /// reported a start of its own.
    ppid: u32,
    /// When its reports stopped (`ReportsEnd::timestamp_ns`): output or a
    /// file write of its own stamped later than this, by the rule of
    /// [`LiveCommands::reported_again`], ends the state.
    since_ns: u64,
    /// Its start time when it became silent here (its identity across pid
    /// reuse), when it could be read.
    started_at: Option<SystemTime>,
}

/// What a traced process last reported of itself, as far as a silent
/// ancestor's silence is concerned ([`LiveCommands::adopt_silent_descendants`]).
#[derive(Debug, Clone, Copy)]
struct Reported {
    /// A `CommandStart` was reported for it: it reported when it started (by
    /// itself, or by a parent that reports), so it did not inherit a silence
    /// from the process that forked it.
    started: bool,
    /// When it last reported (nanoseconds since the Unix epoch): the stamp
    /// of its latest output or file write, or the arrival of its start. A
    /// process under the pid that started more than a second later is
    /// another one.
    at_ns: u64,
}

/// The most processes remembered in [`LiveCommands::reported`]; past it,
/// those gone are forgotten.
const MAX_REPORTED: usize = 4096;

/// The monitor task's state.
struct LiveCommands {
    config: AntiHaltingConfig,
    session_id: String,
    engine: Arc<HangDiagnosticEngine>,
    emitter: Option<Arc<dyn EventEmitter>>,
    consumer: Option<tokio::task::JoinHandle<()>>,
    conclusions: mpsc::UnboundedReceiver<StallConclusion>,
    timeline_rx: Option<mpsc::UnboundedReceiver<AntiHaltingEvent>>,
    session_events: Option<mpsc::UnboundedSender<RecordedSessionEvent>>,
    timeline_events: bool,
    max_commands: usize,
    commands: HashMap<u64, LiveCommand>,
    /// Which traced processes are the agent's commands, and their trees: the
    /// rule the recorder's snapshot trigger shares ([`CommandPlacement`]).
    /// Every command it places is monitored, or declined.
    placement: CommandPlacement,
    incidents: VecDeque<OpenIncident>,
    /// The published snapshot of [`Self::incidents`], refreshed by
    /// [`Self::publish_open_incidents`] after every change.
    open_incidents: OpenStallIncidents,
    queued_output: Arc<AtomicUsize>,
    capacity_warned: bool,
    identity_mismatch_warned: bool,
    /// `[anti_halting.process_timeouts]`, validated.
    process_timeouts: ProcessTimeouts,
    /// What the recorded agent's capability record says, for commands that
    /// report no agent of their own.
    agent_capability: ForegroundDeliveryCapability,
    /// The monitors' reminder clock, when not real time.
    clock: Option<Arc<dyn MonitorClock>>,
    /// The class-1 producer's input, for conclusions this task publishes
    /// itself ([`Self::deliver_in_band`]'s queue-delivery degradation); `None`
    /// without a channel and after session end.
    ladder: Option<LadderEventForwarder>,
    /// Background-launch reports no monitored command matched yet.
    pending_launches: VecDeque<(Instant, BackgroundLaunch)>,
    /// How many periodic checks ran: the idle floor's test counts them.
    checks_run: Arc<std::sync::atomic::AtomicU64>,
    /// The taken-over commands of an `auto_background` delivery: Agent Harbor
    /// owns their trees, so [`Self::finish`] terminates and reaps them at
    /// session end ([`BackgroundProcessManager::terminate_all`]). Configured
    /// by `[anti_halting.interactive_background]`.
    background: ah_background_proc::BackgroundProcessManager,
    /// The seam that detaches a hung foreground command from the agent; `None`
    /// when the recorder installed no transport (the in-band conclusion then
    /// degrades to queue delivery). See [`CommandTakeover`].
    takeover: Option<Arc<dyn CommandTakeover>>,
    /// The **session's** behavioural detectors (M12): one further
    /// [`AntiHaltingMonitor`], used for nothing but its [`LoopDetector`] and
    /// [`StallDetector`].
    ///
    /// A loop and a thinking stall are properties of the **agent across
    /// commands**, and the monitors above watch one command each: a monitor
    /// that sees one command can never see a repeat of it, and one that is
    /// created when a command starts and dropped when it ends cannot measure
    /// time spent not running commands at all. So the session keeps one
    /// monitor of its own, which never starts a process
    /// ([`AntiHaltingMonitor::record_command_action`] rather than
    /// `start_command`) and whose conclusions reach the queue through
    /// [`BehaviourEventForwarder`].
    ///
    /// [`LoopDetector`]: ah_loop_detector::LoopDetector
    /// [`StallDetector`]: ah_stall_detector::StallDetector
    behaviour: AntiHaltingMonitor,
    /// The behavioural detectors' class-1 consumer, when the session has a
    /// notification channel.
    behaviour_consumer: Option<tokio::task::JoinHandle<()>>,
    /// The sender of the commands' returns from a person (ICH1 D5), when the
    /// session has a notification channel; see [`CommandReturnSender`].
    command_returns: Option<CommandReturnSender>,
    /// The task that publishes them as `command.returned` lines.
    command_returns_consumer: Option<tokio::task::JoinHandle<()>>,
    /// Files the session has written so far (the shim's `FileWrite`s and the
    /// agent's own successful file-edit tool calls): the thinking-stall
    /// detector's progress counter.
    session_writes: usize,
    /// Bytes of command output the session has produced so far: the other
    /// progress counter, so a command that prints while it works keeps the
    /// baseline moving.
    session_output_bytes: u64,
    /// The last command the command-trace shim reported the agent ran, as
    /// its monitor was told it. A new one is meaningful progress; running
    /// the same one again is not.
    last_command: Option<String>,
    /// The last command the agent's own command tool call ran
    /// ([`AgentActivity::CommandRun`]), compared the same way. Kept apart
    /// from [`Self::last_command`] because the two sources spell one run
    /// differently (the shell the shim saw, the command string the agent
    /// wrote), so comparing across them would make every repeat look new.
    last_command_call: Option<String>,
    /// Commands run so far that were not a repeat of the one before them
    /// from the same source: the thinking-stall detector's third progress
    /// counter ([`AntiHaltingMonitor::update_workspace_progress`]).
    new_commands: u64,
    /// Monitored commands recognised as **test runs**, by key: the test
    /// command, remembered until its exit code says whether it passed
    /// ([`AntiHaltingMonitor::record_test_run`]).
    test_commands: HashMap<u64, String>,
    /// Traced processes whose reports stopped while they go on, by pid
    /// ([`Self::reports_ended`]).
    silent: HashMap<u32, SilentProcess>,
    /// The monitored commands whose output is unknown now, as their monitors
    /// were last told ([`Self::refresh_output_unknown`]).
    output_unknown: HashSet<u64>,
    /// What traced processes last reported, by pid ([`Reported`]): a process
    /// that reports is never taken as silent for its ancestor's silence.
    reported: HashMap<u32, Reported>,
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
            agent_capability,
            clock,
            takeover,
            takeover_harness: _,
            open_incidents,
            timeline_events,
        } = setup;
        let engine = engine.unwrap_or_else(|| {
            Arc::new(HangDiagnosticEngine::for_current_platform(
                config.to_engine_config(),
            ))
        });
        let (tap, conclusions) = mpsc::unbounded_channel();
        let mut emitters: Vec<Arc<dyn EventEmitter>> = vec![Arc::new(ConclusionTap(tap))];
        let timeline_rx = if timeline_events && session_events.is_some() {
            let (tx, rx) = mpsc::unbounded_channel();
            emitters.push(Arc::new(TimelineTap(tx)));
            Some(rx)
        } else {
            None
        };
        // M7's class-1 producer, attached to every monitor of the session.
        let mut ladder = None;
        // M12's: the behavioural detectors' conclusions and their
        // retractions, on a channel of their own because they are not ladder
        // events about a command.
        let mut behaviour_consumer = None;
        // ICH1 D5's: the session's commands coming back from a person, on the
        // same channel, from a task of their own the hand-over observer feeds.
        #[cfg(unix)]
        let (command_returns, command_returns_consumer) = match &channel {
            Some(channel) => {
                let (sender, receiver) = mpsc::unbounded_channel();
                (
                    Some(Arc::new(std::sync::Mutex::new(Some(sender)))),
                    Some(tokio::spawn(channel.clone().run_command_returns(receiver))),
                )
            }
            None => (None, None),
        };
        #[cfg(not(unix))]
        let (command_returns, command_returns_consumer): (Option<CommandReturnSender>, _) =
            (None, None);
        let consumer = match channel {
            Some(channel) => {
                let (forwarder, receiver) = LadderEventForwarder::channel();
                emitters.push(Arc::new(forwarder.clone()));
                ladder = Some(forwarder);
                let (behaviour, behaviour_receiver) = BehaviourEventForwarder::channel();
                emitters.push(Arc::new(behaviour));
                behaviour_consumer = Some(tokio::spawn(
                    channel.clone().run_behaviour(behaviour_receiver),
                ));
                Some(tokio::spawn(channel.run(receiver)))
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
            process_timeouts_mode = %config.process_timeouts.mode,
            reminder_initial_ms = config.process_timeouts.backoff.initial().as_millis() as u64,
            reminder_multiplier = config.process_timeouts.backoff.multiplier(),
            reminder_cap_ms = config.process_timeouts.backoff.cap().as_millis() as u64,
            agent_capability = %agent_capability.basis,
            "monitoring the session's live commands"
        );
        // The session id names the items the watchdog opens itself, for a
        // command a person could answer that the agent did not hand over
        // (the fallback routing of AAH-AREQ5, ICH1 D3).
        let background = ah_background_proc::BackgroundProcessManager::new(
            config.interactive_background.to_manager_config(),
        )
        .with_session_id(&session_id);
        // A command taken over through the transport is still its keeper's
        // child, and the keeper reports its exit ([`CommandTakeover::taken_over_exits`],
        // recorded on every tick), so a command that ends while with a person
        // is reported with its real exit status (ICH1 D5).
        #[cfg(unix)]
        let background = if takeover.is_some() {
            background.with_exit_reports()
        } else {
            background
        };
        // The session's crash-recovery lease exists from here on, before
        // anything is taken over: a recorder killed with `SIGKILL` leaves a
        // restarted Agent Harbor the session to look for, and every
        // subsequent takeover adds its tree's identities to it
        // (`specs/Agent-Anti-Halting.md` § "Cleanup Safety Guarantees" item 3).
        #[cfg(unix)]
        let background = match ah_background_proc::LeaseJournal::open(&session_id) {
            Some(lease) => background.with_lease(lease),
            None => {
                warn!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    session_id = %session_id,
                    "no crash-recovery lease for this session; a command it takes over \
                     would outlive an Agent Harbor killed with SIGKILL"
                );
                background
            }
        };
        // A command handed to a person (`ah agent ask-user`) and its return
        // are recorded with the session, where the inbox folds them into its
        // `interactive_command` item (ICH1 D0). The manager calls the
        // observer synchronously, from this task, so it only sends.
        // The same transitions reach the agent as `command.returned` lines on
        // its `ah agent notifications` (ICH1 D5).
        #[cfg(unix)]
        let background = if session_events.is_some() || command_returns.is_some() {
            let events = session_events.clone();
            let returns = command_returns.clone();
            let session = session_id.clone();
            background.with_handover_observer(Box::new(move |transition| {
                if let Some(returns) = &returns {
                    if let Some(returned) = command_return_of(&transition) {
                        let sender =
                            returns.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some(sender) = sender.as_ref() {
                            if sender.send(returned).is_err() {
                                warn!(
                                    component = "ah-agents",
                                    operation = "live_anti_halting",
                                    session_id = %session,
                                    "the notification channel is gone; a command's return from \
                                     a person is not reported on the monitor"
                                );
                            }
                        }
                    }
                }
                if let Some(events) = &events {
                    if events.send(handover_session_event(transition)).is_err() {
                        warn!(
                            component = "ah-agents",
                            operation = "live_anti_halting",
                            session_id = %session,
                            "the session's event sink is gone; a hand-over event is not recorded"
                        );
                    }
                }
            }))
        } else {
            background
        };
        let process_timeouts = config.process_timeouts;
        // The session's behavioural detectors share the engine (it is never
        // asked for a diagnosis here) and every emitter, so their conclusions
        // travel the same way the ladder's do.
        let mut behaviour = AntiHaltingMonitor::with_engine(config.clone(), Arc::clone(&engine));
        let shared: Arc<dyn EventEmitter> = Arc::new(BroadcastEventEmitter::new(emitters));
        behaviour.set_event_emitter(Arc::clone(&shared));
        if let Some(clock) = &clock {
            behaviour.set_clock(Arc::clone(clock));
        }
        Self {
            placement: CommandPlacement::new(agent_host_pid, session_id.clone()),
            config,
            session_id,
            engine,
            emitter: Some(shared),
            consumer,
            conclusions,
            timeline_rx,
            session_events,
            timeline_events,
            max_commands,
            commands: HashMap::new(),
            incidents: VecDeque::new(),
            open_incidents,
            queued_output,
            capacity_warned: false,
            identity_mismatch_warned: false,
            process_timeouts,
            agent_capability,
            clock,
            ladder,
            pending_launches: VecDeque::new(),
            checks_run: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            background,
            takeover,
            behaviour,
            behaviour_consumer,
            command_returns,
            command_returns_consumer,
            session_writes: 0,
            session_output_bytes: 0,
            last_command: None,
            last_command_call: None,
            new_commands: 0,
            test_commands: HashMap::new(),
            silent: HashMap::new(),
            output_unknown: HashSet::new(),
            reported: HashMap::new(),
        }
    }

    async fn run(mut self, mut inputs: mpsc::UnboundedReceiver<LiveInput>) {
        let mut tick = tokio::time::interval(self.config.sampling_interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Whether an input arrived since the last check. A session with no
        // command running, nothing taken over and nothing standing has
        // nothing for a tick to decide, so it sleeps until its next input
        // instead of waking every sampling interval.
        let mut unchecked = true;
        loop {
            let ticking = unchecked || self.needs_ticks();
            tokio::select! {
                input = inputs.recv() => match input {
                    Some(LiveInput::Shutdown(done)) => {
                        self.finish().await;
                        if let Some(done) = done {
                            let _ = done.send(());
                        }
                        return;
                    }
                    Some(input) => {
                        self.handle(input);
                        unchecked = true;
                    }
                    None => {
                        self.finish().await;
                        return;
                    }
                },
                _ = tick.tick(), if ticking => {
                    self.check();
                    unchecked = false;
                }
            }
        }
    }

    /// Whether a check has anything to find that only time can bring: a
    /// command to watch, a taken-over tree's deadline, or a behavioural
    /// conclusion that stands or may stand.
    fn needs_ticks(&self) -> bool {
        !self.commands.is_empty()
            || !self.background.is_empty()
            || self.behaviour.checks_need_time()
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
            } => {
                // A start never ends a process's silence: the parent of a
                // `posix_spawn`ed child reports the child's start after the
                // spawn returns, so it can be stamped after the child's own
                // record, and the message does not say who sent it. The
                // child's output after an exec does end it.
                self.note_report(pid, true, wall_clock_ns());
                self.started(command_id, pid, ppid, &executable, &args, marks);
            }
            LiveInput::Output {
                command_id,
                stream,
                data,
                timestamp_ns,
            } => {
                // Saturating: a test feeds inputs that never went through
                // `observe`'s accounting.
                let len = data.len();
                let _ = self.queued_output.fetch_update(
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                    |queued| Some(queued.saturating_sub(len)),
                );
                if let Ok(pid) = u32::try_from(command_id) {
                    self.note_report(pid, false, timestamp_ns);
                    self.reported_again(pid, timestamp_ns);
                }
                // Before the chunk is recorded: a monitor told that its
                // output is known again drops what it kept from before, and
                // this chunk is then the first of the known output.
                self.refresh_output_unknown();
                self.output(command_id, stream, &data);
            }
            LiveInput::End {
                command_id,
                exit_code,
                signal,
            } => {
                // An ended process no longer makes its command's output
                // unknown, whenever its end was stamped.
                if let Ok(pid) = u32::try_from(command_id) {
                    self.silent.remove(&pid);
                    self.reported.remove(&pid);
                }
                self.ended(command_id, exit_code, signal);
            }
            LiveInput::FileWrite {
                command_id,
                path,
                bytes_written,
                timestamp_ns,
            } => {
                if let (Ok(pid), Some(at)) = (u32::try_from(command_id), timestamp_ns) {
                    self.note_report(pid, false, at);
                    self.reported_again(pid, at);
                }
                self.file_written(command_id, &path, bytes_written);
            }
            LiveInput::ReportsEnd {
                command_id,
                pid,
                ppid,
                executable,
                timestamp_ns,
            } => self.reports_ended(command_id, pid, ppid, &executable, timestamp_ns),
            LiveInput::BackgroundLaunch(launch) => self.background_launched(launch),
            LiveInput::Activity(activity) => self.agent_activity(activity),
            #[cfg(unix)]
            LiveInput::Control(op, reply) => {
                let session_id = self.session_id.clone();
                let answer = self.background.answer_control(&session_id, op);
                // The caller may have given up (its deadline, a Ctrl-C);
                // the work is done either way.
                let _ = reply.send(answer);
            }
            #[cfg(unix)]
            LiveInput::Watch(id, reply) => {
                // A watcher that gave up drops the watch with the reply.
                let _ = reply.send(self.background.watch_control(&id));
            }
            LiveInput::EndTakenOver(done) => {
                self.terminate_taken_over();
                let _ = done.send(());
            }
            LiveInput::Shutdown(_) => {}
        }
        // A start places processes, and an end or a release removes
        // commands: either can change which command a silent process
        // belongs to.
        self.refresh_output_unknown();
        self.take_conclusions();
    }

    /// The process `pid` (`command_id`, child of `ppid`, running
    /// `executable`) stopped reporting at `since_ns` while it goes on
    /// (`ReportsEnd`): until it reports again, the command it belongs to has
    /// unknown output, never none. The record itself concludes, extends and
    /// ends nothing (`specs/Agent-Anti-Halting.md`, "Output unknown").
    fn reports_ended(
        &mut self,
        command_id: u64,
        pid: u32,
        ppid: u32,
        executable: &str,
        since_ns: u64,
    ) {
        // Only a live process can make output unknown: one already gone (its
        // end may have arrived first, on another connection) prints nothing
        // more.
        let started_at = match self.engine.inspector().get_process_info(pid) {
            Ok(info) if info.state == ProcessState::Zombie => return,
            // Another parent here than the one reported: not this process
            // (the shim ran in a PID namespace), as `start_monitoring` holds.
            Ok(info) if ppid != 0 && info.ppid != ppid => return,
            // Started after the record: a later process under a reused pid.
            Ok(info) if started_after(info.start_time, since_ns) => return,
            Ok(info) => Some(info.start_time),
            Err(InspectError::ProcessNotFound(_) | InspectError::ProcessExited(_)) => {
                debug!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    pid,
                    "a process whose reports ended is already gone"
                );
                return;
            }
            Err(_) => None,
        };
        debug!(
            component = "ah-agents",
            operation = "live_anti_halting",
            session_id = %self.session_id,
            pid,
            ppid,
            "a traced process stopped reporting; its command's output is unknown until it \
             reports again"
        );
        self.mark_silent(
            pid,
            SilentProcess {
                command: None,
                command_id,
                ppid,
                since_ns,
                started_at,
            },
        );
        // After `vfork` parent and child share memory, and with it the
        // shim's silence (Command-Execution-Tracing.md § 10). A child that
        // stops reporting before an exec of its own runs its parent's image,
        // which is how a vfork child looks; a forked one looks the same, and
        // is taken alike rather than miss the parent's silence. A child that
        // exec'ed runs an image of its own and leaves its parent as it is.
        // Only a parent inside a monitored command's tree: the agent itself
        // re-executing its own image (a sandbox helper) must not make every
        // command under it unknown.
        if ppid > 1 {
            if let Ok(parent) = self.engine.inspector().get_process_info(ppid) {
                if parent.state != ProcessState::Zombie
                    && parent.exe.to_string_lossy() == executable
                {
                    let parent = SilentProcess {
                        command: None,
                        command_id: command_id_for_pid(ppid),
                        ppid: parent.ppid,
                        since_ns,
                        started_at: Some(parent.start_time),
                    };
                    if let Some(command) = self.silent_command(&parent) {
                        self.mark_silent(
                            ppid,
                            SilentProcess {
                                command: Some(command),
                                ..parent
                            },
                        );
                    }
                }
            }
        }
    }

    /// Record `pid` as silent; the refresh after every input places it. A
    /// second record for the same process (it exec'ed, and the new image
    /// stopped too) moves the mark forward, never back.
    fn mark_silent(&mut self, pid: u32, silent: SilentProcess) {
        if self.silent.get(&pid).is_some_and(|known| known.since_ns >= silent.since_ns) {
            return;
        }
        self.silent.insert(pid, silent);
    }

    /// The process `pid` reported, stamped `at_ns`; `started` for a start
    /// ([`Reported`]).
    fn note_report(&mut self, pid: u32, started: bool, at_ns: u64) {
        if !self.reported.contains_key(&pid) && self.reported.len() >= MAX_REPORTED {
            let engine = Arc::clone(&self.engine);
            self.reported.retain(|&known, _| still_running(&engine, known, None));
            if self.reported.len() >= MAX_REPORTED {
                self.reported.clear();
            }
        }
        let entry = self.reported.entry(pid).or_insert(Reported { started, at_ns });
        if started {
            // A start names the process now under the pid: what an earlier
            // one reported is not its own.
            *entry = Reported { started, at_ns };
        } else {
            entry.at_ns = entry.at_ns.max(at_ns);
        }
    }

    /// Whether `process` reports for itself, as far as a silence that began
    /// at `since_ns` is concerned: a start was reported for it, or it
    /// reported output or a file write stamped after that silence, or it is
    /// the root of a monitored command.
    fn reports_for_itself(&self, process: &ah_proc_inspect::ProcessInfo, since_ns: u64) -> bool {
        if self.commands.contains_key(&command_id_for_pid(process.pid)) {
            return true;
        }
        self.reported.get(&process.pid).is_some_and(|reported| {
            !started_after(process.start_time, reported.at_ns)
                && (reported.started
                    || reported.at_ns > since_ns.saturating_add(LATE_REPORT_TOLERANCE_NS))
        })
    }

    /// The process `pid` reported output or a file write stamped `at`: if
    /// it was silent, this ends that when it is more than
    /// [`LATE_REPORT_TOLERANCE_NS`] later than the record. Messages travel
    /// on separate connections, so order is the timestamps', never the
    /// arrival's: an earlier one is a late arrival from before the reports
    /// stopped, still counted as what it is by the caller.
    fn reported_again(&mut self, pid: u32, at: u64) {
        let Some(silent) = self.silent.get(&pid) else {
            return;
        };
        if at > silent.since_ns.saturating_add(LATE_REPORT_TOLERANCE_NS) {
            self.silent.remove(&pid);
            debug!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id = %self.session_id,
                pid,
                "a traced process reports again; its command's output is known"
            );
        }
    }

    /// The monitored command a silent process belongs to: the one its own
    /// `command_id` places it in, or else its parent's, for a child forked
    /// without an exec that never reported a start.
    fn silent_command(&self, silent: &SilentProcess) -> Option<u64> {
        let monitored = |key: u64| self.commands.contains_key(&key).then_some(key);
        self.attribute(silent.command_id)
            .and_then(monitored)
            .or_else(|| self.attribute(u64::from(silent.ppid)).and_then(monitored))
    }

    /// The live processes below a silent process that inherited its
    /// silence become silent with it: forked children inherit the shim's
    /// silence and send no record of their own
    /// (Command-Execution-Tracing.md § 10). Run by every check while the
    /// silent process lives, since once it has exited its children can no
    /// longer be found through it.
    ///
    /// A process that reports for itself ([`Self::reports_for_itself`]: it
    /// reported a start, or reported after the silence began, or is a
    /// monitored command's root) did not inherit it, and neither did
    /// anything below it: it and its subtree are left out, so that a silence
    /// never spreads past the processes that share it. A descendant that
    /// reports later ends its own state by its next output or file write and
    /// is not taken again.
    fn adopt_silent_descendants(&mut self) {
        if self.silent.is_empty() {
            return;
        }
        let mut adopted = Vec::new();
        // Every silent process is walked, also one below another: a walk
        // stops at a process that reported for itself, and such a process
        // can be silent of its own (it sent its own `ReportsEnd`), with
        // children of its own that inherited that. A process listed by two
        // walks is taken once.
        for (&pid, silent) in &self.silent {
            let Ok(tree) = self.engine.inspector().get_process_tree(pid) else {
                continue;
            };
            let mut children: HashMap<u32, Vec<&ah_proc_inspect::ProcessInfo>> = HashMap::new();
            for process in tree.iter().filter(|process| process.pid != pid) {
                children.entry(process.ppid).or_default().push(process);
            }
            // Walk down from the silent process, stopping at every process
            // that reports for itself; `seen` guards against a cycle in a
            // tree read while it changes.
            let mut pending = vec![pid];
            let mut seen = HashSet::from([pid]);
            while let Some(parent) = pending.pop() {
                for &process in children.get(&parent).into_iter().flatten() {
                    if !seen.insert(process.pid)
                        || process.state == ProcessState::Zombie
                        || self.reports_for_itself(process, silent.since_ns)
                    {
                        continue;
                    }
                    pending.push(process.pid);
                    if self.silent.contains_key(&process.pid) {
                        continue;
                    }
                    adopted.push((
                        process.pid,
                        SilentProcess {
                            command: silent.command,
                            command_id: command_id_for_pid(process.pid),
                            ppid: process.ppid,
                            since_ns: silent.since_ns,
                            started_at: Some(process.start_time),
                        },
                    ));
                }
            }
        }
        for (pid, mut silent) in adopted {
            // Placed in its own command when it is one, else its ancestor's.
            silent.command = self.silent_command(&silent).or(silent.command);
            self.silent.entry(pid).or_insert(silent);
        }
    }

    /// Tell every monitor whose command's output became unknown, or known
    /// again, since the last call ([`AntiHaltingMonitor::set_output_unknown`]).
    fn refresh_output_unknown(&mut self) {
        if self.silent.is_empty() && self.output_unknown.is_empty() {
            return;
        }
        let unplaced: Vec<(u32, Option<u64>)> = self
            .silent
            .iter()
            .filter(|(_, silent)| silent.command.is_none())
            .map(|(&pid, silent)| (pid, self.silent_command(silent)))
            .collect();
        for (pid, command) in unplaced {
            if let Some(silent) = self.silent.get_mut(&pid) {
                silent.command = command;
            }
        }
        let now: HashSet<u64> = self
            .silent
            .values()
            .filter_map(|silent| silent.command)
            .filter(|key| self.commands.contains_key(key))
            .collect();
        for key in now.symmetric_difference(&self.output_unknown) {
            if let Some(command) = self.commands.get_mut(key) {
                let unknown = now.contains(key);
                command.monitor.set_output_unknown(unknown);
                info!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    session_id = %self.session_id,
                    pid = command.pid,
                    output_unknown = unknown,
                    "{}",
                    if unknown {
                        "a process of a command's tree stopped reporting; its output is unknown \
                         and leaves the progress score"
                    } else {
                        "every process of a command's tree reports again; its output is known"
                    }
                );
            }
        }
        self.output_unknown = now;
    }

    /// Forget the silent processes that ended or are gone: they no longer
    /// make their command's output unknown. Run by every check, since such a
    /// process reports no end of its own.
    fn forget_gone_silent(&mut self) {
        if self.silent.is_empty() {
            return;
        }
        let engine = Arc::clone(&self.engine);
        self.silent
            .retain(|pid, silent| still_running(&engine, *pid, silent.started_at));
        self.refresh_output_unknown();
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
        self.placement.tree_of(pid)
    }

    /// A traced process started: place it ([`CommandPlacement`]) and act
    /// on what that decided.
    fn started(
        &mut self,
        command_id: u64,
        pid: u32,
        ppid: u32,
        executable: &str,
        args: &[String],
        marks: StartMarks,
    ) {
        let placements = self.placement.started(
            TracedStart {
                command_id,
                pid,
                ppid,
                executable,
                args,
                marks,
            },
            self.engine.inspector(),
        );
        for placement in placements {
            match placement {
                Placement::Command {
                    key,
                    pid,
                    ppid,
                    executable,
                    args,
                    reported_agent,
                } => {
                    let description = describe(&executable, &args);
                    if !self.start_monitoring(
                        key,
                        pid,
                        ppid,
                        description,
                        &args,
                        reported_agent.as_ref(),
                    ) {
                        self.placement.decline(key);
                    }
                }
                // A later report about a monitored process (it exec'ed, or
                // reported itself after its parent did) re-describes the same
                // command.
                Placement::Restarted {
                    key,
                    executable,
                    args,
                } => self.restarted(key, &executable, &args),
                Placement::Joined {
                    root,
                    executable,
                    args,
                    ..
                } => {
                    if is_agent_harbor_monitor(&executable, &args) {
                        self.release(
                            root,
                            "it runs Agent Harbor's `ah agent notifications`, which waits by design",
                        );
                    }
                }
                Placement::Released { key, reason, .. } => self.stop_released(key, reason),
            }
        }
    }

    /// A later report about the monitored command `key`'s process.
    fn restarted(&mut self, key: u64, executable: &str, args: &[String]) {
        if is_agent_harbor_monitor(executable, args) {
            self.release(
                key,
                "it runs Agent Harbor's `ah agent notifications`, which waits by design",
            );
            return;
        }
        let description = describe(executable, args);
        let Some(command) = self.commands.get_mut(&key) else {
            return;
        };
        if command.monitor.active_command() != Some(description.as_str()) {
            let _ = command.monitor.update_command(description);
        }
        command.args = args.to_vec();
        // What it executes now may be what the agent said it left running.
        self.match_pending_launches(key);
    }

    /// Start a monitor for the command `key`, process `pid`, started by the
    /// agent's `ppid`. Returns whether it is monitored.
    fn start_monitoring(
        &mut self,
        key: u64,
        pid: u32,
        ppid: u32,
        description: String,
        args: &[String],
        reported_agent: Option<&ReportedAgent>,
    ) -> bool {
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
            return false;
        }
        // The process's identity, so its end is noticed even if nothing
        // reports it — and so a recycled pid is never mistaken for it. A pid
        // whose process here has another parent than the one reported is not
        // this process (the shim ran in a PID namespace): it cannot be
        // inspected, so it is not monitored.
        let started_at = match self.engine.inspector().get_process_info(pid) {
            Ok(info) if info.state == ProcessState::Zombie => return false,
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
                return false;
            }
            Ok(info) => Some(info.start_time),
            Err(InspectError::ProcessNotFound(_) | InspectError::ProcessExited(_)) => return false,
            Err(_) => None,
        };
        let mut monitor =
            AntiHaltingMonitor::with_engine(self.config.clone(), Arc::clone(&self.engine));
        if let Some(emitter) = &self.emitter {
            monitor.set_event_emitter(Arc::clone(emitter));
        }
        if let Some(clock) = &self.clock {
            monitor.set_clock(Arc::clone(clock));
        }
        if let Err(error) = monitor.start_command(pid, description.clone()) {
            warn!(
                component = "ah-agents",
                operation = "live_anti_halting",
                pid,
                "could not start monitoring a command: {error}"
            );
            return false;
        }
        debug!(
            component = "ah-agents",
            operation = "live_anti_halting",
            session_id = %self.session_id,
            pid,
            command_key = key,
            "monitoring a command"
        );
        // The session's behavioural detectors see every command the agent
        // ran, which is what makes a `command_loop` (or an `oscillation`)
        // visible at all, and a new command is meaningful progress for the
        // thinking-stall detector's baseline.
        self.behaviour.record_command_action(&description);
        if is_test_command(&description) {
            self.test_commands.insert(key, description.clone());
        }
        if self.last_command.as_deref() != Some(description.as_str()) {
            self.new_commands = self.new_commands.saturating_add(1);
        }
        self.last_command = Some(description.clone());
        self.commands.insert(
            key,
            LiveCommand {
                monitor,
                pid,
                started_at,
                gone_since: None,
                stdout_probe: Some(Vec::new()),
                exit_watch: exit_watch::ExitWatch::open(pid, started_at),
                args: args.to_vec(),
                launch: CommandLaunch::Foreground,
                capability: reported_agent.map(ReportedAgent::foreground_delivery),
                reported_agent: reported_agent.cloned(),
                delivery: None,
            },
        );
        self.adopt_children_of(key);
        self.match_pending_launches(key);
        true
    }

    /// Stop monitoring `key` without treating it as ended: it was not a
    /// command (`reason`). A stall concluded for it is dropped unconfirmed.
    fn release(&mut self, key: u64, reason: &str) {
        self.placement.forget(key);
        self.stop_released(key, reason);
    }

    /// Stop the monitor of `key`, which the placement no longer tracks as a
    /// command (`reason`), without treating it as ended.
    fn stop_released(&mut self, key: u64, reason: &str) {
        let Some(mut command) = self.commands.remove(&key) else {
            return;
        };
        let _ = command.monitor.stop_command(None);
        self.take_conclusions();
        self.incidents.retain(|open| open.stalled != key);
        self.publish_open_incidents();
        info!(
            component = "ah-agents",
            operation = "live_anti_halting",
            session_id = %self.session_id,
            pid = command.pid,
            "not monitoring a process for stalls: {reason}"
        );
    }

    /// Fold into the new command `key` the processes the placement finds
    /// were started inside it although they reached the monitor first
    /// ([`CommandPlacement::adopt_into`]): a command whose stall was already
    /// concluded stays as it is (its line stands until it ends); every other
    /// command taken for one meanwhile stops being monitored.
    fn adopt_children_of(&mut self, key: u64) {
        let concluded: HashSet<u64> = self.incidents.iter().map(|open| open.stalled).collect();
        for (other, _) in self.placement.adopt_into(key, |other| concluded.contains(&other)) {
            if let Some(mut child) = self.commands.remove(&other) {
                let _ = child.monitor.stop_command(None);
            }
        }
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
        // Output is progress: a command that prints while it works keeps the
        // session's thinking-stall baseline moving.
        self.session_output_bytes = self.session_output_bytes.saturating_add(data.len() as u64);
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
        if let Some(key) = self.placement.ended(command_id) {
            self.finish_command(key, exit_code, signal);
        }
    }

    fn file_written(&mut self, command_id: u64, path: &str, bytes_written: u64) {
        if let Some(command) =
            self.attribute(command_id).and_then(|key| self.commands.get_mut(&key))
        {
            command.monitor.record_file_write(path);
        }
        // A file written is the clearest sign the session moved on, for the
        // thinking-stall detector's baseline as much as for an incident's
        // recovery.
        self.session_writes = self.session_writes.saturating_add(1);
        self.behaviour.record_file_write(path);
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
        self.placement.forget(key);
        let Some(mut command) = self.commands.remove(&key) else {
            return;
        };
        let monitor_code = exit_code.filter(|_| signal.is_none());
        // A test command's outcome is its exit code: the loop detector's
        // `test_loop` is "the same test run again with the same result", and
        // what the substrate observes is the command and how it ended.
        if let Some(test) = self.test_commands.remove(&key) {
            let result = match monitor_code {
                Some(0) => TestResult::Passed,
                Some(code) => TestResult::Failed {
                    message: format!("exit code {code}"),
                },
                None => TestResult::Failed {
                    message: match signal {
                        Some(signal) => format!("killed by signal {signal}"),
                        None => "ended without an exit code".to_string(),
                    },
                },
            };
            self.behaviour.record_test_run(test, result);
        }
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
        self.publish_open_incidents();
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
        self.drain_timeline_events();
    }

    /// Project queued [`AntiHaltingEvent`]s into
    /// [`RecordedSessionEvent::AntiHalting`] timeline events, enriched with
    /// command context and bounded evidence summaries.
    fn drain_timeline_events(&mut self) {
        if !self.timeline_events {
            return;
        }
        let Some(mut rx) = self.timeline_rx.take() else {
            return;
        };
        let mut pending = Vec::new();
        while let Ok(event) = rx.try_recv() {
            pending.push(event);
        }
        self.timeline_rx = Some(rx);
        let Some(events_tx) = self.session_events.clone() else {
            return;
        };
        for event in pending {
            let ctx = self.timeline_context_for(&event);
            if let Some(projected) = event.to_timeline_session_event(&ctx) {
                let _ = events_tx.send(projected);
            }
        }
    }

    fn timeline_context_for(&self, event: &AntiHaltingEvent) -> AntiHaltingTimelineContext {
        let mut ctx = AntiHaltingTimelineContext::default();
        if let Some(pid) = event.pid() {
            if let Some(cmd) = self.commands.values().find(|c| c.pid == pid) {
                if let Some(id) = cmd.monitor.active_command_id() {
                    ctx.command_id = id.to_string();
                }
                ctx.command = cmd.args.join(" ");
            }
        }
        match event {
            AntiHaltingEvent::StallConcluded { conclusion, .. } => {
                ctx.command_id = conclusion.subject.command_id.clone();
                if let Some(path) = &conclusion.bundle_path {
                    populate_evidence_from_bundle(path, &mut ctx);
                }
                #[cfg(unix)]
                {
                    if let Ok(key) = self.background.resolve(&conclusion.subject.command_id) {
                        if self.background.has_terminal(key) {
                            ctx.pty_attachable = true;
                        }
                    }
                }
            }
            AntiHaltingEvent::StallReminded { reminder, .. } => {
                ctx.command_id = reminder.diagnosis.subject.command_id.clone();
                if let Some(path) = &reminder.diagnosis.bundle_path {
                    populate_evidence_from_bundle(path, &mut ctx);
                }
                ctx.pty_attachable = reminder.background_managed;
            }
            _ => {}
        }
        ctx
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
            let resolved = self.commands.get(&stalled).and_then(|command| command.delivery.clone());
            info!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id = %self.session_id,
                pid = conclusion.subject.pid,
                diagnosis_id = %conclusion.diagnosis_id,
                intervention_id = %incident.intervention_id,
                category = conclusion.category.code(),
                delivery = ?conclusion.delivery,
                process_timeouts_mode = %resolved.as_ref().map_or("monitor", |r| r.mode.as_str()),
                reason = %resolved.as_ref().map_or("", |r| r.reason.as_str()),
                "concluded a live command's stall; the agent is notified (termination is not \
                 configured)"
            );
            if conclusion.delivery == StallDelivery::InBand {
                self.deliver_in_band(&conclusion, stalled);
            }
            if self.incidents.len() >= MAX_OPEN_INCIDENTS {
                self.incidents.pop_front();
            }
            self.incidents.push_back(OpenIncident {
                incident,
                stalled,
                preexisting: self.commands.keys().copied().filter(|key| *key != stalled).collect(),
            });
            self.publish_open_incidents();
        }
        self.drain_timeline_events();
    }

    /// Republish the open incidents for readers outside this task
    /// ([`OpenStallIncidents`]).
    fn publish_open_incidents(&self) {
        self.open_incidents.publish(
            self.incidents
                .iter()
                .map(|open| OpenStallIncident {
                    intervention_id: open.incident.intervention_id.clone(),
                    stall_type: open.incident.stall_type.clone(),
                })
                .collect(),
        );
    }

    /// One tick: notice commands whose process is gone, and check the rest.
    fn check(&mut self) {
        self.checks_run.fetch_add(1, Ordering::Relaxed);
        self.adopt_silent_descendants();
        self.forget_gone_silent();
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
            // The delivery in force if this check concludes the stall.
            let capability = command.capability.as_ref().unwrap_or(&self.agent_capability);
            let resolved = self.process_timeouts.resolve(&command.launch, capability);
            command.monitor.set_stall_delivery(resolved.delivery);
            command.delivery = Some(resolved);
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
                    // command ends, and nothing more is done about it — but
                    // for its reminders, which the monitor publishes itself.
                    HangAction::Kill => {
                        if let Some(reminder) = &result.reminder {
                            debug!(
                                component = "ah-agents",
                                operation = "live_anti_halting",
                                pid = command.pid,
                                reminder = reminder.reminder,
                                next_in_secs = reminder.next_in.as_secs(),
                                "a concluded command is still running; reminded"
                            );
                        }
                    }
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
        // The session's behavioural detectors (M12). Their input is the
        // cumulative progress of the session; `check_*` publishes a
        // conclusion the first time a pattern stands and retracts it when it
        // stops ([`AntiHaltingMonitor::check_loop_detection`]).
        self.behaviour.update_workspace_progress(
            self.session_writes,
            self.session_output_bytes,
            self.new_commands,
        );
        if let Some(feedback) = self.behaviour.check_loop_detection() {
            debug!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id = %self.session_id,
                kind = ?feedback.kind,
                "the agent loop detector reports a repeated pattern"
            );
        }
        if let Some(feedback) = self.behaviour.check_stall_detection() {
            debug!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id = %self.session_id,
                kind = ?feedback.kind,
                "the thinking-stall detector reports no meaningful progress"
            );
        }
        // The auto-termination watchdog of the taken-over (`auto_background`)
        // trees: every tick, a tree left without interaction for
        // `[anti_halting.interactive_background] timeout` is terminated through
        // its containment handle (`specs/Agent-Anti-Halting.md` § "Cleanup
        // Safety Guarantees" item 4) — unless a person could answer it: a
        // command on a terminal showing a secret prompt, or one whose deadline
        // came with no agent action since its timer last started, is handed
        // to a person instead (the fallback routing, reported through the
        // hand-over observer). Nothing to do while none is taken over.
        if !self.background.is_empty() {
            // First what the transport's keepers reaped: a command with a
            // person that ended closes below with its real exit status.
            #[cfg(unix)]
            self.record_taken_over_exits();
            for expired in self.background.cleanup_expired() {
                info!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    session_id = %self.session_id,
                    pid = expired.pid,
                    "auto-terminated a taken-over command left without interaction for its \
                     interactive_background timeout"
                );
            }
        }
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

    /// Deliver an `auto_background` (`StallDelivery::InBand`) conclusion.
    ///
    /// The hung foreground command is taken over through the installed
    /// [`CommandTakeover`] transport: its tool call completes with the
    /// synthetic exit code 119 and the `[AH-ANTI-HALT]` block as its output,
    /// and the surviving process tree is adopted into the
    /// [`BackgroundProcessManager`] (snapshot / send-keys / kill, and
    /// terminated at session end). The class-1 producer then publishes nothing
    /// for the conclusion — it reached the agent in-band — while its reminders
    /// still follow on the queue (phase 1).
    ///
    /// When no transport is installed, or the takeover cannot be completed
    /// cleanly, the conclusion is instead published on the session's queue as a
    /// `monitor` delivery — the safe degradation the deliverable requires, so
    /// the agent's call is never left hanging and the process is never left
    /// half-detached; see [`CommandTakeover`] and `specs/Agent-Anti-Halting.md`.
    fn deliver_in_band(&mut self, conclusion: &StallConclusion, stalled: u64) {
        if self.try_take_over(conclusion, stalled) {
            // The command is Agent Harbor's now, which is what lets the
            // reminders that follow name the commands that drive it.
            if let Some(command) = self.commands.get_mut(&stalled) {
                command.monitor.record_taken_over();
            }
            info!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id = %self.session_id,
                pid = conclusion.subject.pid,
                diagnosis_id = %conclusion.diagnosis_id,
                "took the hung foreground command over (auto_background); the agent's tool call \
                 returned exit 119 with the [AH-ANTI-HALT] block, and Agent Harbor now owns its \
                 tree"
            );
            return;
        }
        info!(
            component = "ah-agents",
            operation = "live_anti_halting",
            session_id = %self.session_id,
            pid = conclusion.subject.pid,
            diagnosis_id = %conclusion.diagnosis_id,
            "the stall resolved to auto_background but no takeover transport could complete it; \
             delivering it on the session's queue instead (safe degradation)"
        );
        let Some(ladder) = &self.ladder else {
            return;
        };
        ladder.emit(AntiHaltingEvent::StallConcluded {
            conclusion: StallConclusion {
                delivery: StallDelivery::Monitor,
                ..conclusion.clone()
            },
            timestamp_secs: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs()),
        });
    }

    /// Attempt the `auto_background` takeover of the command `stalled`.
    ///
    /// Returns `true` when the command was detached from the agent and its tree
    /// adopted into the background manager (in-band delivery complete), `false`
    /// when the caller must degrade to queue delivery.
    fn try_take_over(&mut self, conclusion: &StallConclusion, stalled: u64) -> bool {
        let Some(takeover) = self.takeover.clone() else {
            return false;
        };
        let Some(command) = self.commands.get(&stalled) else {
            return false;
        };
        // Ask the manager before detaching anything: once the agent has been
        // told the command ended, a refusal would leave a tree nobody owns.
        if !self.background_accepts_a_takeover(conclusion.subject.pid) {
            return false;
        }
        let block = self.anti_halt_block(conclusion, command);
        self.detach_and_adopt(
            conclusion.subject.command_id.as_str(),
            conclusion.subject.pid,
            block,
            &takeover,
        )
    }

    /// Drive the transport and take ownership of what it detaches.
    ///
    /// Ownership is **reserved before the agent is told anything**: the
    /// transport calls [`TakeoverRequest::reserve`] once it holds the
    /// command's I/O and only commits if that succeeds, so by the time its
    /// `Ok` comes back the containment handle is already in hand and adopting
    /// the tree cannot fail. A transport that returns `Ok` without reserving
    /// is in breach of the contract; rather than leave a detached command in
    /// no manager, the tree is adopted the fallible way and, failing that,
    /// terminated.
    #[cfg(unix)]
    fn detach_and_adopt(
        &mut self,
        command_id: &str,
        pid: u32,
        block: ah_background_proc::AntiHaltBlock,
        takeover: &Arc<dyn CommandTakeover>,
    ) -> bool {
        let mut reserved: Option<ah_background_proc::PreparedTakeover> = None;
        let detached = {
            let background = &self.background;
            let mut reserve = |root_pid: u32, start: u64, terminal| {
                let prepared = background
                    .prepare_take_over(root_pid, start, terminal)
                    .map_err(|error| error.to_string())?;
                reserved = Some(prepared);
                Ok(())
            };
            let request = TakeoverRequest {
                command_id,
                pid,
                block: &block,
                reserve: &mut reserve,
            };
            takeover.take_over(request)
        };
        if let Err(error) = detached {
            warn!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id = %self.session_id,
                pid,
                "the takeover transport could not detach the command: {error}"
            );
            // Nothing reached the agent, so nothing is owed an owner; a
            // reservation taken on the way is released without terminating
            // the command, which is still the agent's. Released, not
            // dropped: on Linux the reservation has already moved the tree
            // into a cgroup of Agent Harbor's making, and dropping the
            // handle would leave the agent's own command inside a directory
            // nothing owns, no lease names and nothing will ever remove.
            if let Some(prepared) = reserved {
                prepared.release();
            }
            return false;
        }
        match reserved {
            Some(prepared) => {
                let cmd_line = block.command.clone();
                let classification = block.classification.clone();
                let last_output = block.last_output.clone();
                let rendered_block = block.render();
                // Adopted under the id the block just printed, so every
                // `ah agent …` command the agent was told to run resolves it.
                let key = self.background.adopt_prepared_as(prepared, block.command, command_id);
                // The classification the block printed is what an inbox item
                // shows if the command is later handed to a person
                // (`ah agent ask-user`).
                self.background.set_classification(key, &classification);
                if self.timeline_events {
                    if let Some(events_tx) = &self.session_events {
                        let has_terminal = self.background.has_terminal(key);
                        let now_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.as_millis() as u64);
                        let evidence = serde_json::json!({
                            "stdoutTail": last_output,
                            "backgroundManaged": true,
                        });
                        let _ = events_tx.send(RecordedSessionEvent::anti_halting(
                            ah_rest_api_contract::SessionAntiHaltingEvent {
                                kind: b"interactive_backgrounded".to_vec(),
                                command_id: command_id.as_bytes().to_vec(),
                                pid,
                                command: cmd_line.as_bytes().to_vec(),
                                classification: classification.as_bytes().to_vec(),
                                confidence_bps: 0,
                                diagnostic_level: Vec::new(),
                                summary: format!(
                                    "Backgrounded stalled command to interactive PTY ({command_id})"
                                )
                                .into_bytes(),
                                evidence_json: serde_json::to_vec(&evidence).unwrap_or_default(),
                                recovery_action: b"backgrounded_interactive_pty".to_vec(),
                                feedback: rendered_block.into_bytes(),
                                pty_attachable: has_terminal,
                                timestamp: now_ms,
                            },
                        ));
                    }
                }
                true
            }
            None => self.adopt_unreserved(pid, command_id, block.command),
        }
    }

    #[cfg(not(unix))]
    fn detach_and_adopt(
        &mut self,
        _command_id: &str,
        _pid: u32,
        _block: ah_background_proc::AntiHaltBlock,
        _takeover: &Arc<dyn CommandTakeover>,
    ) -> bool {
        false
    }

    /// A transport reported a completed takeover without reserving ownership
    /// (a contract breach). The command has left the agent, so it must not be
    /// left unowned: adopt it, and terminate it if even that fails.
    #[cfg(unix)]
    fn adopt_unreserved(&mut self, pid: u32, command_id: &str, name: String) -> bool {
        warn!(
            component = "ah-agents",
            operation = "live_anti_halting",
            session_id = %self.session_id,
            pid,
            "the takeover transport released the agent's call without reserving ownership of \
             the command; adopting it late"
        );
        match self.background.take_over_as(pid, name, command_id, None) {
            Ok(_) => true,
            Err(error) => {
                warn!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    session_id = %self.session_id,
                    pid,
                    "the detached command could not be adopted ({error}); terminating it rather \
                     than leaving it running with no owner"
                );
                // SAFETY: the command leads its own process group (the keeper
                // put it in a session of its own before detaching it).
                unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
                false
            }
        }
    }

    /// Whether the session's background manager will accept a taken-over tree
    /// now (`[anti_halting.interactive_background]` enabled and below
    /// `max_concurrent`); logs why not.
    #[cfg(unix)]
    fn background_accepts_a_takeover(&self, pid: u32) -> bool {
        match self.background.ensure_can_take_over() {
            Ok(()) => true,
            Err(error) => {
                info!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    session_id = %self.session_id,
                    pid,
                    "not taking the hung command over: {error}"
                );
                false
            }
        }
    }

    /// No platform but Unix can contain a taken-over tree yet, so nothing is
    /// ever detached there.
    #[cfg(not(unix))]
    fn background_accepts_a_takeover(&self, _pid: u32) -> bool {
        false
    }

    /// Build the agent-visible `[AH-ANTI-HALT]` block for `command`'s
    /// conclusion: its classification, the command line, the interaction
    /// commands, and the recommended non-interactive alternatives from
    /// `ah_hang_diag::remediation` when the configuration shows them.
    fn anti_halt_block(
        &self,
        conclusion: &StallConclusion,
        command: &LiveCommand,
    ) -> ah_background_proc::AntiHaltBlock {
        let settings = &self.config.interactive_background;
        let alternatives = if settings.show_alternatives {
            ah_hang_diag::remediation::get_remediation_actions(conclusion.category)
                .into_iter()
                .map(|action| match action.example {
                    Some(example) => format!("{}: {example}", action.description),
                    None => action.description,
                })
                .collect()
        } else {
            Vec::new()
        };
        ah_background_proc::AntiHaltBlock {
            command: describe(
                command.args.first().map(String::as_str).unwrap_or_default(),
                &command.args,
            ),
            command_id: conclusion.subject.command_id.clone(),
            pid: conclusion.subject.pid,
            // The lowercase taxonomy name the incident and the spec's block
            // use (`interactive`, `network`, …), not the four-letter code.
            classification: ah_command_trace_server::anti_halting::stall_type_for(
                conclusion.category,
            )
            .to_string(),
            // The classification confidence stays behind the evidence-bundle
            // reference with the rest of the diagnosis prose; the block names
            // the category and points at `ah agent evidence show <bundle>`.
            confidence: None,
            last_output: Vec::new(),
            auto_terminate_in: settings.timeout,
            alternatives,
            show_alternatives: settings.show_alternatives,
            // Not known until the transport has the command's I/O: the relay
            // sets it when the keeper hands over a pseudo-terminal
            // (`relay_takeover`).
            on_pseudo_terminal: false,
        }
    }

    /// Something the agent itself did, from its native session file.
    fn agent_activity(&mut self, activity: AgentActivity) {
        match activity {
            // A tool call is one model round trip: what the thinking-stall
            // detector counts for `analysis_paralysis`. It is deliberately
            // not counted as progress — asking for a tool is not making a
            // change.
            AgentActivity::ToolCall => self.behaviour.record_api_call(),
            // A file read feeds both detectors: the loop detector's
            // `read_loop` and the thinking-stall detector's `research_loop`.
            AgentActivity::FileRead(path) => self.behaviour.record_file_read(path),
            // A command the agent ran through its own tool is a new command
            // run unless it repeats the one its last such call ran: the same
            // progress a shim-reported command is, from the one source that
            // sees the command when the shim cannot.
            AgentActivity::CommandRun(command) => {
                if self.last_command_call.as_deref() != Some(command.as_str()) {
                    self.new_commands = self.new_commands.saturating_add(1);
                }
                self.last_command_call = Some(command);
            }
            // A new human instruction is a fresh start: whatever the agent
            // was repeating, it was just told something else, and the clock
            // for "no meaningful progress" starts again. Both standing
            // conclusions are retracted by the clearing this emits.
            AgentActivity::UserTurn => {
                self.behaviour.clear_loop_history();
                self.behaviour.reset_stall_baseline();
                // The reset baseline holds zero counters and the session's
                // are cumulative: re-baseline at where they stand now, or the
                // next tick would take everything the session ever wrote,
                // printed or ran for progress made after the instruction, and
                // clear what the agent did since (the reads a research loop
                // is made of) along with it.
                self.behaviour.update_workspace_progress(
                    self.session_writes,
                    self.session_output_bytes,
                    self.new_commands,
                );
                self.last_command = None;
                self.last_command_call = None;
            }
        }
    }

    /// The agent left a command running in the background: mark the command
    /// it names, or keep the report until that command starts.
    fn background_launched(&mut self, launch: BackgroundLaunch) {
        match self.command_launched_as(&launch) {
            Some(key) => self.mark_background(key, &launch),
            None => {
                debug!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    session_id = %self.session_id,
                    launch = ?launch,
                    "the agent reported a command left running that no monitored command \
                     matches yet; keeping the report"
                );
                if self.pending_launches.len() >= MAX_PENDING_LAUNCHES {
                    self.pending_launches.pop_front();
                }
                self.pending_launches.push_back((Instant::now(), launch));
            }
        }
    }

    /// The monitored command `launch` names, if one does.
    fn command_launched_as(&self, launch: &BackgroundLaunch) -> Option<u64> {
        self.commands
            .iter()
            .find(|(_, command)| launch.names(command, self.engine.inspector()))
            .map(|(key, _)| *key)
            .or_else(|| match launch {
                // A tree member's pid names its command.
                BackgroundLaunch::Pid(pid) => self.placement.member_of(*pid),
                _ => None,
            })
    }

    /// Match the reports kept for `key`'s command (it just started, or was
    /// re-described), dropping those that waited too long.
    fn match_pending_launches(&mut self, key: u64) {
        self.pending_launches.retain(|(at, _)| at.elapsed() < PENDING_LAUNCH_TTL);
        let Some(command) = self.commands.get(&key) else {
            return;
        };
        let inspector = self.engine.inspector();
        let Some(position) = self
            .pending_launches
            .iter()
            .position(|(_, launch)| launch.names(command, inspector))
        else {
            return;
        };
        if let Some((_, launch)) = self.pending_launches.remove(position) {
            self.mark_background(key, &launch);
        }
    }

    /// `key`'s command runs in the background: no foreground tool call waits
    /// on it.
    fn mark_background(&mut self, key: u64, launch: &BackgroundLaunch) {
        let Some(command) = self.commands.get_mut(&key) else {
            return;
        };
        if matches!(command.launch, CommandLaunch::Background { .. }) {
            return;
        }
        info!(
            component = "ah-agents",
            operation = "live_anti_halting",
            session_id = %self.session_id,
            pid = command.pid,
            launch = ?launch,
            "the agent left a command running in the background; a stall in it is delivered on \
             the session's queue"
        );
        command.launch = CommandLaunch::Background {
            evidence: launch.describe(),
        };
    }

    /// Record with the session's manager the exits the takeover transport's
    /// keepers reported since the last tick ([`CommandTakeover::taken_over_exits`]).
    #[cfg(unix)]
    fn record_taken_over_exits(&mut self) {
        let Some(takeover) = &self.takeover else {
            return;
        };
        for (pid, wait_status) in takeover.taken_over_exits() {
            let Some(exit) = ah_background_proc::CommandExit::from_wait_status(wait_status) else {
                continue;
            };
            if !self.background.record_exit(pid, exit) {
                debug!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    session_id = %self.session_id,
                    pid,
                    wait_status,
                    "a reported exit names no taken-over command of this session"
                );
            }
        }
    }

    /// Terminate and reap every taken-over (`auto_background`) process tree:
    /// session end, or the owner's [`LiveInput::EndTakenOver`] just before
    /// it. A command still with a person closes its hand-over item here
    /// (`HandoverTransition::Ended`, terminated).
    fn terminate_taken_over(&mut self) {
        let survivors = self.background.terminate_all();
        if !survivors.is_empty() {
            warn!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id = %self.session_id,
                ?survivors,
                "some taken-over background process trees survived session-end teardown"
            );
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
        self.placement.forget_all();
        // A session that ends with a loop or a thinking stall standing must
        // not leave the line on the queue: the agent is gone, so the
        // condition no longer holds.
        self.behaviour.clear_loop_history();
        self.behaviour.reset_stall_baseline();
        self.test_commands.clear();
        // Session end: Agent Harbor owns every taken-over (`auto_background`)
        // process tree, because the agent harness was told the command exited
        // 119, so terminate and reap them all before the session reaches a
        // terminal state (`specs/Agent-Anti-Halting.md` § "Cleanup Safety
        // Guarantees" item 2). A session with no takeover leaves nothing to do.
        self.terminate_taken_over();
        // Every return is sent by now (teardown closed what was still with a
        // person); with the sender gone, the publishing task drains and ends.
        if let Some(returns) = self.command_returns.take() {
            returns.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        }
        if let Some(consumer) = self.command_returns_consumer.take() {
            if tokio::time::timeout(CHANNEL_DRAIN_TIMEOUT, consumer).await.is_err() {
                warn!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    session_id = %self.session_id,
                    "the notification channel did not drain within {} s; a command's return \
                     from a person may not have reached the monitor",
                    CHANNEL_DRAIN_TIMEOUT.as_secs()
                );
            }
        }
        if !self.incidents.is_empty() {
            debug!(
                component = "ah-agents",
                operation = "live_anti_halting",
                session_id = %self.session_id,
                open = self.incidents.len(),
                "the session ended with stall incidents unconfirmed"
            );
            self.incidents.clear();
            self.publish_open_incidents();
        }
        // The monitors are gone; with these last references the forwarder's
        // sender closes and the producer ends after acting on what it has.
        self.emitter = None;
        self.ladder = None;
        self.behaviour =
            AntiHaltingMonitor::with_engine(self.config.clone(), Arc::clone(&self.engine));
        if let Some(consumer) = self.behaviour_consumer.take() {
            if tokio::time::timeout(CHANNEL_DRAIN_TIMEOUT, consumer).await.is_err() {
                warn!(
                    component = "ah-agents",
                    operation = "live_anti_halting",
                    session_id = %self.session_id,
                    "the behavioural notification channel did not drain within {} s; a standing \
                     loop or thinking-stall notification may not have been retracted",
                    CHANNEL_DRAIN_TIMEOUT.as_secs()
                );
            }
        }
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

/// Whether a process that started at `started` started after `since_ns`
/// (command-trace nanoseconds since the Unix epoch), past a second of margin
/// for the coarser start time `/proc` gives: then it is not the process a
/// record stamped `since_ns` was about.
fn started_after(started: SystemTime, since_ns: u64) -> bool {
    let since = SystemTime::UNIX_EPOCH + Duration::from_nanos(since_ns);
    started.duration_since(since).is_ok_and(|after| after > Duration::from_secs(1))
}

/// The wall clock in nanoseconds since the Unix epoch, as the command-trace
/// shim stamps its messages; 0 for a clock set before the epoch.
fn wall_clock_ns() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| {
        u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
    })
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

/// What an agent reported when a tool call returned while the command it
/// started keeps running: the identity, in the agent's own words, of the
/// command it left in the background.
///
/// Read from the agent's native session file by [`AgentBackgroundLaunches`];
/// each form is the one the agent's tool result carries (the strings were
/// read from the agents' sources and bundles, versions as noted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackgroundLaunch {
    /// The command's process id — Gemini CLI (0.64): "Command is running in
    /// background. PID: <pid>." and "Command moved to background (PID: <pid>)."
    /// (the pid of the shell it spawned, the monitored command).
    Pid(u32),
    /// The file the command's standard output is written to — Claude Code
    /// (2.1.140–2.1.322): "… Output is being written to: <path>" on every way
    /// a Bash command reaches the background (`run_in_background`, its timeout
    /// auto-backgrounding, Ctrl+B, an interrupted turn, and from 2.1.311 a
    /// background sub-agent's foreground-command cap). Claude Code points the
    /// shell's standard output at that file itself, so the monitored command
    /// is the one whose descriptor 1 is it, or whose relay's is when the
    /// takeover transport interposed on it ([`standard_output_reaches`]).
    OutputFile(PathBuf),
    /// The command string of the tool call — Codex unified exec: a result
    /// saying "Process running with session ID <n>" returned after its yield
    /// time while the `exec_command`'s `cmd` keeps running; the shell runs
    /// that string as its command-string argument.
    CommandString(String),
}

impl BackgroundLaunch {
    /// Whether this report names the monitored `command` (`inspector` reads
    /// its standard output). Claude Code's output file names only a command
    /// that reports a Claude Code version the wording was verified for
    /// ([`ReportedAgent::background_reports_verified`]).
    fn names(&self, command: &LiveCommand, inspector: &dyn ProcessInspector) -> bool {
        match self {
            Self::Pid(reported) => *reported == command.pid,
            Self::OutputFile(path) => {
                command
                    .reported_agent
                    .as_ref()
                    .is_some_and(ReportedAgent::background_reports_verified)
                    && standard_output_reaches(inspector, command.pid, path)
            }
            Self::CommandString(text) => command.args.iter().skip(1).any(|arg| arg == text),
        }
    }

    /// For the log and the resolution's reason; never the command string
    /// (it can carry credentials).
    fn describe(&self) -> String {
        match self {
            Self::Pid(pid) => format!("the agent reported pid {pid} left running"),
            Self::OutputFile(path) => format!(
                "the agent reported the command's output file {} left running",
                path.display()
            ),
            Self::CommandString(_) => {
                "the agent reported the tool call's command left running".to_string()
            }
        }
    }
}

/// How many processes of the takeover transport's relay can stand between a
/// command and the descriptors the agent gave it: the relay, which keeps
/// them, and the keeper it forks, which starts the command
/// (`ah-command-relay` `relay.rs`, `interpose`).
const RELAY_DEPTH: usize = 2;

/// Whether the file `path` is what the agent gave the command `pid` as its
/// standard output: descriptor 1 of the command itself, or — when the takeover
/// transport interposed on it — descriptor 1 of the relay standing in for it.
///
/// The relay keeps the agent's descriptors where the agent put them and the
/// command gets a pipe in place of a regular file (`ah-command-relay`
/// `stdio.rs`: "a regular file becomes a pipe"), so the task output file
/// Claude Code names is the relay's standard output, not the shell's. Between
/// them the keeper holds copies at descriptors 10 and up, with `/dev/null` on
/// its 0–2 (`keeper.rs`, `plan`); those copies are not read: only a standard
/// output identifies the command, so a descriptor some process merely holds
/// (a leaked one) names nothing. Only parents that are the relay are looked
/// through, at most [`RELAY_DEPTH`] of them, and the walk stops at the first
/// that is not: a relay above a plain parent does not stand in for this
/// command. A relay is recognised by its executable or `argv[0]` file name
/// ([`ah_command_trace_proto::command_relay::is_command_relay`]); a process
/// posing as one would also need the reported file as its standard output.
fn standard_output_reaches(inspector: &dyn ProcessInspector, pid: u32, path: &Path) -> bool {
    if standard_output_is(inspector, pid, path) {
        return true;
    }
    let mut current = pid;
    for _ in 0..RELAY_DEPTH {
        let Ok(info) = inspector.get_process_info(current) else {
            return false;
        };
        let parent = info.ppid;
        if parent == 0 || parent == current {
            return false;
        }
        let Ok(relay) = inspector.get_process_info(parent) else {
            return false;
        };
        if !ah_command_trace_proto::command_relay::is_command_relay(
            &relay.exe.to_string_lossy(),
            &relay.cmdline,
        ) {
            return false;
        }
        if standard_output_is(inspector, parent, path) {
            return true;
        }
        current = parent;
    }
    false
}

/// Whether two paths name the same file, after resolving links (macOS's
/// `/tmp` is a link to `/private/tmp`); a path that cannot be resolved is
/// compared as written.
fn same_file(left: &Path, right: &Path) -> bool {
    let canonical =
        |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canonical(left) == canonical(right)
}

/// Whether descriptor 1 of `pid` is the file `path`.
fn standard_output_is(inspector: &dyn ProcessInspector, pid: u32, path: &Path) -> bool {
    let Ok(descriptors) = inspector.enumerate_fds(pid) else {
        return false;
    };
    let Some(stdout) = descriptors
        .iter()
        .find(|descriptor| descriptor.fd == 1)
        .and_then(|descriptor| descriptor.path.as_deref())
    else {
        return false;
    };
    same_file(Path::new(stdout), path)
}

/// The most shell tool calls remembered while they await their result.
const MAX_PENDING_SHELL_CALLS: usize = 256;

/// Recognises, in an agent's native session events (the recorder's session
/// watcher), a **command the agent left running in the background**: a tool
/// result returned while the command its tool call started keeps running.
///
/// The live monitor's foreground/background signal ([`CommandLaunch`]):
/// background launches leave no trace in the process tree (module docs), so
/// the agent's own report is the only one. A result that does not identify the
/// command it left running — or an agent whose results this does not know —
/// reports nothing, and the command stays foreground, the safe default.
///
/// Each agent's wording is read **only in that agent's results**
/// ([`Self::for_agent`]: the agent the recorder's session watcher watches), so
/// one agent's phrase quoted in another's tool output names nothing. Claude
/// Code's is pinned to the versions it was verified for, by the version each
/// command reports ([`CLAUDE_CODE_BACKGROUND_REPORTS`]). Gemini CLI's and
/// Codex's commands report no version and none is probed, so theirs are pinned
/// to the agent alone: a changed wording matches nothing, and the command
/// stays foreground.
#[derive(Debug, Default)]
pub struct AgentBackgroundLaunches {
    /// Whose wording this reads; `None` (the default) reads nothing.
    reporter: Option<BackgroundReporter>,
    /// Codex `exec_command` calls awaiting their result: tool id → `cmd`.
    shell_calls: HashMap<String, String>,
}

/// An agent whose report of a command left running in the background was read
/// from its sources ([`BackgroundLaunch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackgroundReporter {
    /// "Output is being written to: <path>".
    ClaudeCode,
    /// "Command is running in background. PID: <pid>." / "Command moved to
    /// background (PID: <pid>)."
    GeminiCli,
    /// "Process running with session ID <n>", with the call's `cmd`.
    Codex,
}

impl AgentBackgroundLaunches {
    /// The reader of `agent`'s tool results. An agent whose wording was not
    /// read from its sources (every other agent, including Gemini CLI forks)
    /// reports nothing: its commands stay foreground.
    #[must_use]
    pub fn for_agent(agent: &ah_core::AgentType) -> Self {
        use ah_core::AgentType;
        let reporter = match agent {
            AgentType::ClaudeCode => Some(BackgroundReporter::ClaudeCode),
            AgentType::Gemini => Some(BackgroundReporter::GeminiCli),
            AgentType::Codex => Some(BackgroundReporter::Codex),
            _ => None,
        };
        Self {
            reporter,
            shell_calls: HashMap::new(),
        }
    }

    /// Observe one session entry; returns the command left running when
    /// `entry` is a tool result that reports one.
    pub fn observe(
        &mut self,
        entry: &crate::session_watchers::SessionEntryType,
    ) -> Option<BackgroundLaunch> {
        use crate::session_watchers::SessionEntryType;
        let reporter = self.reporter?;
        match entry {
            SessionEntryType::ToolUse {
                tool_id: Some(tool_id),
                args,
                ..
            } if reporter == BackgroundReporter::Codex => {
                if let Some(command) = args.get("cmd").and_then(serde_json::Value::as_str) {
                    if self.shell_calls.len() >= MAX_PENDING_SHELL_CALLS {
                        self.shell_calls.clear();
                    }
                    self.shell_calls.insert(tool_id.clone(), command.to_string());
                }
                None
            }
            SessionEntryType::ToolResult {
                tool_id, content, ..
            } => {
                let command = self.shell_calls.remove(tool_id);
                background_launch_in(reporter, content, command)
            }
            _ => None,
        }
    }
}

/// The command a tool result of `reporter` reports left running, if it
/// reports one; `command` is the result's tool call's command string, when it
/// had one.
fn background_launch_in(
    reporter: BackgroundReporter,
    result: &str,
    command: Option<String>,
) -> Option<BackgroundLaunch> {
    match reporter {
        // "Output is being written to: <path>" (with or without the colon in
        // some versions' other task kinds), the path ending the sentence.
        BackgroundReporter::ClaudeCode => {
            let at = result.find("Output is being written to")?;
            let rest = result[at + "Output is being written to".len()..].trim_start_matches(':');
            let path = rest.split_whitespace().next()?.trim_end_matches(['.', ';', ',']);
            (path.starts_with('/') || path.starts_with('\\') || path.get(1..2) == Some(":"))
                .then(|| BackgroundLaunch::OutputFile(PathBuf::from(path)))
        }
        // "Command is running in background. PID: <pid>." and "Command moved
        // to background (PID: <pid>)."
        BackgroundReporter::GeminiCli => {
            if !(result.contains("Command is running in background")
                || result.contains("moved to background"))
            {
                return None;
            }
            let at = result.find("PID: ")?;
            let digits: String =
                result[at + "PID: ".len()..].chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u32>().ok().map(BackgroundLaunch::Pid)
        }
        // Unified exec: the result header says the process is still running
        // — the header, not the command's output after "Output:", which the
        // command itself writes; its call's `cmd` is the command string.
        BackgroundReporter::Codex => {
            let header = result.split("\nOutput:").next().unwrap_or(result);
            header
                .contains("Process running with session ID")
                .then_some(command)
                .flatten()
                .map(BackgroundLaunch::CommandString)
        }
    }
}

/// Whether `command` — a command string the agent ran, as the monitor was
/// told it — **runs tests**.
///
/// The loop detector's `test_loop` is "the same test run again with the same
/// result" (`specs/Agent-Anti-Halting.md` § "Agent Loop Detector"), which
/// needs the substrate to know which commands are test runs. It is decided
/// from the command's own words, against the runners this repository and the
/// surveyed agents actually invoke; an unrecognised test runner simply
/// records a `command_loop` instead, which is the same conclusion reached by
/// the other threshold.
///
/// Two things make the match the command's rather than a substring's:
///
///  * a **program position** is the first word, a word after a shell's
///    command-string flag (`sh -c …`, `bash -lc …`) or a word after a
///    separator (`&&`, `||`, `;`, `|`), so `echo cargo test` is not a test
///    run and `bash -c 'cargo test'` is;
///  * a **subcommand** is matched among the words that follow its program,
///    which is what makes `cargo --quiet test` and `just -f justfile test`
///    test runs (an option's value cannot be told from a subcommand without
///    knowing each tool's option arity) while `cargo build --features
///    testing` is not one — `testing` is not the word `test`.
#[must_use]
fn is_test_command(command: &str) -> bool {
    /// Programs whose whole purpose is running tests.
    const TEST_PROGRAMS: &[&str] = &[
        "pytest",
        "jest",
        "vitest",
        "mocha",
        "rspec",
        "nextest",
        "ctest",
        "tox",
        "phpunit",
        "bats",
        "ava",
        "karma",
        "gotestsum",
    ];
    /// `<program> <subcommand>` forms: a program and the subcommand that
    /// makes it a test run.
    const TEST_SUBCOMMANDS: &[(&str, &str)] = &[
        ("cargo", "test"),
        ("cargo", "nextest"),
        ("go", "test"),
        ("npm", "test"),
        ("yarn", "test"),
        ("pnpm", "test"),
        ("bun", "test"),
        ("dotnet", "test"),
        ("swift", "test"),
        ("mvn", "test"),
        ("gradle", "test"),
        ("just", "test"),
        ("make", "test"),
        ("make", "check"),
        ("zig", "test"),
        ("deno", "test"),
    ];
    /// What puts the **next** word in a program position.
    const OPENS_A_COMMAND: &[&str] = &["&&", "||", ";", "|", "("];

    let words: Vec<&str> = command.split_whitespace().collect();
    let base = |word: &str| {
        word.trim_matches(['\'', '"', '(', ';'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(word)
            .trim_end_matches(".exe")
            .to_string()
    };
    for (index, word) in words.iter().enumerate() {
        let in_program_position = index == 0
            || words.get(index - 1).is_some_and(|previous| {
                OPENS_A_COMMAND.contains(previous)
                    // A shell's command-string flag: `-c`, `-lc`, `-ic`, …
                    || (previous.starts_with('-') && previous.ends_with('c'))
            });
        if !in_program_position {
            continue;
        }
        let name = base(word);
        if TEST_PROGRAMS.contains(&name.as_str()) {
            return true;
        }
        // The subcommand is matched among this program's own words, up to
        // the next thing that opens a command.
        let rest = words[index + 1..]
            .iter()
            .take_while(|candidate| !OPENS_A_COMMAND.contains(*candidate))
            .map(|candidate| base(candidate));
        let subcommands: Vec<&str> = TEST_SUBCOMMANDS
            .iter()
            .filter(|(program, _)| *program == name)
            .map(|(_, subcommand)| *subcommand)
            .collect();
        if !subcommands.is_empty()
            && rest.into_iter().any(|word| subcommands.contains(&word.as_str()))
        {
            return true;
        }
    }
    false
}

/// The most file-reading tool calls awaiting their result at once.
const MAX_PENDING_FILE_READS: usize = 256;

/// Recognises, in an agent's native session events (the recorder's session
/// watcher), what the **agent itself** did: its tool calls, the files it
/// read, and a new instruction from a human ([`AgentActivity`]).
///
/// The counterpart of [`AgentFileWrites`] for the signals the behavioural
/// detectors need and the command-trace shim cannot see. A tool call never
/// starts a process unless it runs a command, a file read is a library call
/// inside the agent, and a human typing is not a process event at all.
///
/// A read is reported only when its tool call **succeeded** and named a path,
/// for the same reason a write is: a failed call read nothing.
#[derive(Debug, Default)]
pub struct AgentActivityReader {
    /// Read-tool calls awaiting their result: tool id → path.
    pending: HashMap<String, String>,
}

impl AgentActivityReader {
    /// Observe one session entry, returning everything it says the agent did
    /// (a read-tool call is both a tool call and, once it succeeds, a read).
    pub fn observe(
        &mut self,
        entry: &crate::session_watchers::SessionEntryType,
    ) -> Vec<AgentActivity> {
        use crate::session_watchers::SessionEntryType;
        match entry {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                if let (Some(tool_id), Some(path)) =
                    (tool_id.as_ref(), read_target(tool_name, args))
                {
                    if self.pending.len() >= MAX_PENDING_FILE_READS {
                        self.pending.clear();
                    }
                    self.pending.insert(tool_id.clone(), path);
                }
                // A command tool call is a turn and a command run: the turn
                // is counted first, so the run that follows it ends the
                // deliberation it would otherwise extend.
                let mut activities = vec![AgentActivity::ToolCall];
                activities.extend(command_run(tool_name, args).map(AgentActivity::CommandRun));
                activities
            }
            SessionEntryType::ToolResult {
                tool_id, is_error, ..
            } => self
                .pending
                .remove(tool_id)
                .filter(|_| !is_error)
                .map(|path| vec![AgentActivity::FileRead(path)])
                .unwrap_or_default(),
            SessionEntryType::UserMessage { .. } => vec![AgentActivity::UserTurn],
            SessionEntryType::AgentMessage { .. }
            | SessionEntryType::SessionHeader { .. }
            | SessionEntryType::Unknown { .. } => Vec::new(),
        }
    }
}

/// A tool name with its separators and case removed, so one entry covers
/// `read_file`, `readFile` and `ReadFile`.
fn normalized_tool_name(tool_name: &str) -> String {
    tool_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Whether `tool_name` names a tool whose **whole job** is reading a file.
///
/// The spellings are the ones the nine watched agents actually put in their
/// session files, each pinned by
/// `the_read_tool_spellings_are_the_ones_the_watchers_emit`:
///
/// | Spelling | Agent | Where it is seen |
/// | --- | --- | --- |
/// | `Read` | Claude Code, Codex | `session_watchers/claude_code.rs`, `session_watchers/codex.rs` (Codex maps its own `read` onto it) |
/// | `read` | opencode | `session_watchers/opencode.rs` |
/// | `read_file`, `read_many_files` | Gemini CLI, Qwen Code | `session_watchers/gemini.rs`, `session_watchers/qwen.rs` (Qwen shares Gemini's format) |
/// | `file_read` | the expected-events notifier's normalized vocabulary | `libah-expected-events-notifier` |
/// | `view`, `view_file`, `cat` | the bare forms older Goose releases and several MCP servers register | `llm-api-proxy/src/scenario/tool_profiles.rs` |
/// | `read_text_file` | ACP's own file-reading method, which an agent may expose as a tool of that name | `fs/read_text_file`, e.g. `crates/ah-cli/tests/acp_full_relay.rs` |
/// | `NotebookRead`, `open_notebook`, `read_notebook` | the notebook readers beside Claude Code's `NotebookEdit` | `writes_files` carries the editing half |
///
/// An **overloaded** editor tool — one name whose `command` argument says
/// whether this call reads or writes — is not here; see
/// [`is_overloaded_editor`].
fn reads_files(tool_name: &str) -> bool {
    matches!(
        normalized_tool_name(tool_name).as_str(),
        "read"
            | "readfile"
            | "fileread"
            | "readmanyfiles"
            | "readtextfile"
            | "view"
            | "viewfile"
            | "cat"
            | "opennotebook"
            | "readnotebook"
            | "notebookread"
    )
}

/// Whether `tool_name` names an editor tool **overloaded** on a `command`
/// argument, of whose commands only `view` reads.
///
/// Goose 1.23.x registers its developer extension's editor as
/// `developer__text_editor` and takes `command: view|write|str_replace|insert`
/// (`llm-api-proxy/src/scenario/tool_profiles.rs`, which documents the
/// prefixed names Goose actually executes); Anthropic's own text-editor tool
/// is `str_replace_editor` with the same shape
/// (`libah-expected-events-notifier`). Treating either as a read whatever
/// its `command` would count every edit as a read and turn the
/// read-before-edit shape into a `read_loop`; treating it as never a read
/// would lose Goose's reads entirely.
fn is_overloaded_editor(tool_name: &str) -> bool {
    matches!(
        normalized_tool_name(tool_name).as_str(),
        "developertexteditor" | "strreplaceeditor" | "texteditor" | "strreplacebasededittool"
    )
}

/// The file this tool call **reads**, if it reads one.
fn read_target(tool_name: &str, args: &serde_json::Value) -> Option<String> {
    if reads_files(tool_name) {
        return read_path(args);
    }
    if is_overloaded_editor(tool_name)
        && args.get("command").and_then(serde_json::Value::as_str) == Some("view")
    {
        return read_path(args);
    }
    None
}

/// The file a read-tool call targets: its path argument.
fn read_path(args: &serde_json::Value) -> Option<String> {
    for key in [
        "file_path",
        "path",
        "filename",
        "absolute_path",
        "notebook_path",
        "target_file",
    ] {
        if let Some(path) = args.get(key).and_then(serde_json::Value::as_str) {
            if !path.is_empty() {
                return Some(path.to_string());
            }
        }
    }
    None
}

/// The command this tool call runs, if its tool is one whose **whole job**
/// is running a shell command: the command string, joined with
/// [`shell_words::join`] when the tool takes an argument vector.
///
/// The spellings are the ones the watched agents put in their session files,
/// each pinned by `the_command_tool_spellings_are_the_ones_the_watchers_emit`:
///
/// | Spelling | Agent | Command argument | Where it is seen |
/// | --- | --- | --- | --- |
/// | `Bash` | Claude Code, and Codex's `local_shell_call` and user shell commands | `command` | `session_watchers/claude_code.rs`, `session_watchers/codex.rs` |
/// | `bash` | opencode | `command` | `session_watchers/opencode.rs` |
/// | `exec_command` | Codex's unified exec | `cmd` | `session_watchers/codex.rs` (a `function_call` keeps its name), [`AgentBackgroundLaunches`] |
/// | `shell`, `shell_command` | Codex's older `shell` function (an argument vector) and its `shell_command` (a string) | `command` | the shell tool names `codex-rs/protocol/src/openai_models/guardian.rs` lists beside `exec_command` |
/// | `run_shell_command` | Gemini CLI, Qwen Code | `command` | `session_watchers/gemini.rs`, `session_watchers/qwen.rs` |
/// | `developer__shell` | Goose | `command` | `session_watchers/goose.rs` |
/// | `run_command` | AntiGravity | `CommandLine` | `session_watchers/agy.rs` |
///
/// A call that names no command (an empty or missing argument) is not a run:
/// there is nothing to compare with the run before it, and a tool that was
/// refused before it ran anything is not progress either.
fn command_run(tool_name: &str, args: &serde_json::Value) -> Option<String> {
    let runs_commands = matches!(
        normalized_tool_name(tool_name).as_str(),
        "bash"
            | "execcommand"
            | "shell"
            | "shellcommand"
            | "runshellcommand"
            | "developershell"
            | "runcommand"
    );
    if !runs_commands {
        return None;
    }
    ["command", "cmd", "CommandLine"].iter().find_map(|key| match args.get(key)? {
        serde_json::Value::String(command) => {
            Some(command.clone()).filter(|command| !command.trim().is_empty())
        }
        serde_json::Value::Array(argv) => {
            let words: Vec<&str> = argv.iter().filter_map(serde_json::Value::as_str).collect();
            (!words.is_empty()).then(|| shell_words::join(words))
        }
        _ => None,
    })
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

/// The drop-in replacement to start in place of the recorded command
/// `command`, when it is a protected macOS system binary (`/bin/sh`,
/// `/bin/bash`, …) that the replacement directory Agent Harbor ships has a
/// shim-ready build of (`exec_image_compat::sip_replacement`): the absolute
/// path to start instead, which keeps the command-trace shim where the
/// system binary would drop it or be killed by it. `command` without a slash
/// is found in `path` (this process's `PATH` when `None`) as `execvp` finds
/// it. The propagation hooks make the same substitution for everything a
/// traced process executes; this is the launcher's half, for the image the
/// launcher starts itself. `None` otherwise, and always off macOS.
#[must_use]
pub fn sip_replacement_launch(command: &str, path: Option<&std::ffi::OsStr>) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let search = match path {
            Some(path) => path.to_owned(),
            None => std::env::var_os("PATH").unwrap_or_default(),
        };
        let resolved =
            exec_image_compat::resolve_in_search_path(command.as_bytes(), search.as_bytes())?;
        let tools = exec_image_compat::sandbox_tools_dir()?;
        let replacement = exec_image_compat::sip_replacement(&resolved, &tools)?;
        replacement.into_string().ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (command, path);
        None
    }
}

/// The variable that hands the replacement directory to the command-trace
/// shim's propagation hooks, so a protected system binary any traced process
/// executes is replaced by its shim-ready build
/// (`stackable_hooks::sip_rewrite`): `AH_SANDBOX_TOOLS_DIR` and the directory
/// this process finds ([`exec_image_compat::sandbox_tools_dir`]). Every
/// launcher that injects the shim passes it, so the substitution does not
/// depend on the environment the launcher itself was given. `None` when
/// there is no directory, and always off macOS.
#[must_use]
pub fn sip_replacement_env() -> Option<(String, String)> {
    #[cfg(target_os = "macos")]
    {
        let dir = exec_image_compat::sandbox_tools_dir()?;
        Some((
            exec_image_compat::SANDBOX_TOOLS_DIR_ENV.to_owned(),
            dir.into_os_string().into_string().ok()?,
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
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

/// Whether `executable args…` is Agent Harbor's own `ah agent notifications`
/// (or its `ah agent monitor` alias): the session's notification stream, which
/// an agent runs as a background command and which waits for notifications by
/// design.
fn is_agent_harbor_monitor(executable: &str, args: &[String]) -> bool {
    let words: Vec<&str> =
        std::iter::once(executable).chain(args.iter().map(String::as_str)).collect();
    words.iter().enumerate().any(|(index, word)| {
        is_agent_harbor_program(word)
            && words[index + 1..]
                .windows(2)
                .take(8)
                .any(|pair| pair[0] == "agent" && matches!(pair[1], "notifications" | "monitor"))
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
///
/// The handle must name **the** process monitoring started on, never just a
/// process behind the same number: its exit ends the command. So the opened
/// process is checked against that identity — its id, and its creation time
/// when the inspection engine read one — exactly as [`still_running`] checks
/// a process it inspects, and a watch that names another process is not kept.
mod exit_watch {
    use std::time::SystemTime;

    #[cfg(windows)]
    pub(super) struct ExitWatch(windows::Win32::Foundation::HANDLE);

    #[cfg(windows)]
    impl ExitWatch {
        /// `STILL_ACTIVE`: what `GetExitCodeProcess` answers for a running
        /// process. A process that exits with this code reads as running
        /// until a check finds its pid gone.
        const STILL_ACTIVE: u32 = 259;

        /// Open a watch on the process `pid`, which started at `started_at`
        /// when that is known; `None` when no such process can be opened.
        ///
        /// Two ways an open by id reaches another process are refused:
        ///
        /// * **Another id.** Windows process ids are multiples of four and
        ///   `OpenProcess` ignores an id's two low bits, so `pid + 1` opens
        ///   `pid`'s process (observed on Windows 11; the id is a handle-table
        ///   index, <https://devblogs.microsoft.com/oldnewthing/20080228-00/?p=23283>).
        ///   `GetProcessId` reads back the id the handle really names.
        /// * **A recycled id.** A process object outlives its process while
        ///   anything holds a handle to it, and its id is reused once nothing
        ///   does, so the process behind `pid` now may not be the one that
        ///   started: `GetProcessTimes`' creation time must be `started_at`.
        pub(super) fn open(pid: u32, started_at: Option<SystemTime>) -> Option<Self> {
            use windows::Win32::Foundation::FALSE;
            use windows::Win32::System::Threading::{
                GetProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            };
            // SAFETY: a plain query-rights open of a process by id.
            let watch = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) }
                .ok()
                .map(Self)?;
            // SAFETY: `watch.0` is an open process handle. A failed call
            // answers 0, which is never `pid` (the idle process is not traced).
            if unsafe { GetProcessId(watch.0) } != pid {
                return None;
            }
            match started_at {
                Some(started) if watch.creation_time() != Some(started) => None,
                _ => Some(watch),
            }
        }

        /// When the watched process was created, as `GetProcessTimes` reports
        /// it (<https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes>).
        pub(super) fn creation_time(&self) -> Option<SystemTime> {
            use windows::Win32::Foundation::FILETIME;
            let (mut created, mut exited, mut kernel, mut user) = (
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
            );
            // SAFETY: `self.0` is an open process handle with query rights;
            // the four out-pointers are valid, writable FILETIMEs.
            unsafe {
                windows::Win32::System::Threading::GetProcessTimes(
                    self.0,
                    &mut created,
                    &mut exited,
                    &mut kernel,
                    &mut user,
                )
            }
            .ok()?;
            filetime_to_system_time(
                (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
            )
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

    /// A Windows `FILETIME` value — 100-nanosecond intervals since
    /// 1601-01-01 UTC — as a [`SystemTime`]; `None` before the Unix epoch,
    /// which no process start is
    /// (<https://learn.microsoft.com/en-us/windows/win32/api/minwinbase/ns-minwinbase-filetime>).
    #[cfg(any(windows, test))]
    fn filetime_to_system_time(intervals: u64) -> Option<SystemTime> {
        /// 1601-01-01 to 1970-01-01, in 100-nanosecond intervals.
        const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;
        let since_epoch = intervals.checked_sub(UNIX_EPOCH_AS_FILETIME)?;
        SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_nanos(
            since_epoch.checked_mul(100)?,
        ))
    }

    #[cfg(not(windows))]
    pub(super) struct ExitWatch;

    #[cfg(not(windows))]
    impl ExitWatch {
        pub(super) fn open(_pid: u32, _started_at: Option<SystemTime>) -> Option<Self> {
            None
        }

        pub(super) fn exit_code(&self) -> Option<i32> {
            None
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The conversion lands on the documented epoch offset.
        #[test]
        #[serial_test::parallel(env)]
        fn filetimes_convert_from_their_1601_epoch() {
            assert_eq!(
                filetime_to_system_time(116_444_736_000_000_000),
                Some(SystemTime::UNIX_EPOCH)
            );
            assert_eq!(
                filetime_to_system_time(116_444_736_000_000_000 + 15),
                Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_nanos(1_500))
            );
            assert_eq!(filetime_to_system_time(0), None, "before the Unix epoch");
        }

        /// A watch follows only the process monitoring started on: not one
        /// an aliased id opens, not one whose creation time is another's —
        /// and the process it does follow reports its exit code.
        ///
        /// Fails without the identity checks in [`ExitWatch::open`]: `pid + 1`
        /// opens the child (Windows ignores an id's low two bits), and a
        /// watch whose creation time disagrees is kept, so a command could be
        /// ended by the exit of a process that is not it.
        #[cfg(windows)]
        #[test]
        #[serial_test::parallel(env)]
        fn a_watch_follows_only_the_process_monitoring_started_on() {
            // The child exits with a known code; `child` keeps its handle
            // open, so its process object (and id) stay reserved for it.
            let mut child = std::process::Command::new("cmd.exe")
                .args(["/d", "/c", "exit 7"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn cmd.exe");
            let pid = child.id();
            let status = child.wait().expect("wait for the child");
            assert_eq!(status.code(), Some(7));

            let watch = ExitWatch::open(pid, None).expect("a watch on the child");
            assert_eq!(watch.exit_code(), Some(7));
            let created = watch.creation_time().expect("the child's creation time");
            assert!(
                ExitWatch::open(pid, Some(created)).is_some(),
                "the creation time the engine read is the child's"
            );
            for alias in [pid + 1, pid + 2, pid + 3] {
                assert!(
                    ExitWatch::open(alias, None).is_none(),
                    "id {alias} must not open the process {pid}"
                );
            }
            assert!(
                ExitWatch::open(pid, Some(SystemTime::UNIX_EPOCH)).is_none(),
                "a process created at another time is not the one monitored"
            );
            drop(child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_trace_bridge::command_placement::{AgentSide, MAX_AGENT_SIDE};
    #[cfg(unix)]
    use ah_process_output::ReliableOutput;
    // Every test that uses it is `cfg(unix)`.
    #[cfg(unix)]
    use ah_command_trace_server::anti_halting::InteractiveBackgroundSettings;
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    /// Agent Harbor's own `ah agent notifications`, under its name or its
    /// `ah agent monitor` alias, however it is spelled
    /// (`specs/Agent-Notification-Channel.md` ANC-AREQ7).
    #[test]
    #[serial_test::parallel(env)]
    fn the_notification_monitor_is_recognised() {
        assert!(is_agent_harbor_monitor(
            "/usr/local/bin/ah",
            &args(&["ah", "agent", "notifications", "--session=s"])
        ));
        assert!(is_agent_harbor_monitor(
            "/nix/store/x/bin/.ah-wrapped",
            &args(&[
                "/nix/store/x/bin/.ah-wrapped",
                "agent",
                "notifications",
                "--session=s"
            ])
        ));
        assert!(!is_agent_harbor_monitor(
            "/usr/local/bin/ah",
            &args(&["ah", "agent", "evidence", "show", "notifications"])
        ));
        assert!(is_agent_harbor_monitor(
            "/usr/local/bin/ah",
            &args(&["ah", "agent", "monitor", "--session=s"])
        ));
        assert!(is_agent_harbor_monitor(
            "/nix/store/x/bin/ah",
            &args(&["ah", "--config", "c.toml", "agent", "monitor"])
        ));
        assert!(is_agent_harbor_monitor(
            "/nix/store/x/bin/.ah-wrapped",
            &args(&[
                "/nix/store/x/bin/.ah-wrapped",
                "agent",
                "monitor",
                "--session=s"
            ])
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
    #[serial_test::parallel(env)]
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

        // The command supervisor exists only on Unix
        // (`ah_proc_contain::command_supervisor`).
        #[cfg(unix)]
        {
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
        }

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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn a_full_agent_side_table_forgets_departed_processes() {
        let mut live = scripted(Some(HOST), 8, &[(AGENT, HOST), (9_901, AGENT)]);
        start(&mut live, AGENT, HOST, &["/usr/local/bin/node", "agent.js"]);
        // Processes that ended without a reported end (none is alive).
        for gone in 100_000.. {
            if live.placement.agent_side.len() >= MAX_AGENT_SIDE {
                break;
            }
            live.placement.agent_side.insert(gone, AgentSide::default());
        }
        start(&mut live, 9_901, AGENT, &["/bin/bash", "-c", "make"]);
        assert_eq!(monitored(&live), [9_901], "the agent is still recognised");
        // A helper the agent starts is agent-side by parentage.
        start(
            &mut live,
            9_902,
            AGENT,
            &["/usr/local/bin/node", "helper.js"],
        );
        assert!(
            live.placement.agent_side.contains_key(&9_902),
            "the departed made room"
        );
        assert!(
            live.placement.agent_side.contains_key(&AGENT),
            "the live agent stays"
        );
    }

    /// An agent the user starts through `npx` (`npx @google/gemini-cli`):
    /// the recorded command is `npx`, which runs the package's bin through
    /// a package script; the script is plumbing and the agent it starts is
    /// agent-side, so the agent's commands are monitored. A helper the agent
    /// itself starts through `npx` is plumbing in the same way.
    #[test]
    #[serial_test::parallel(env)]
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
    /// JSON-RPC message), or that runs Agent Harbor's `ah agent notifications`, is
    /// released; a command's ordinary output keeps it monitored.
    #[test]
    #[serial_test::parallel(env)]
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
                (9_006, AGENT),
                (9_007, 9_006),
                (9_008, AGENT),
                (9_009, 9_008),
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
        // Its command string runs the notification channel, so the wrapper
        // is never a command, not even before its child is reported.
        assert_eq!(monitored(&live), [9_003]);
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

        // A Nix-installed `ah` bootstraps the monitor with its own
        // `current_exe()`, which is `makeWrapper`'s `.ah-wrapped`, and
        // Claude Code's Bash tool evals it inside a snapshot-sourcing shell.
        start(
            &mut live,
            9_006,
            AGENT,
            &[
                "/nix/store/x-bash/bin/bash",
                "-c",
                "source /h/.claude/shell-snapshots/snapshot-bash-1.sh 2>/dev/null || true \
                 && eval 'AH_SESSION_ID=s /nix/store/x-ah/bin/.ah-wrapped agent monitor \
                 '\"'\"'--session=s'\"'\"'' < /dev/null && pwd -P >| /tmp/cwd",
            ],
        );
        // Its command string runs the notification channel, so the wrapper
        // is never a command, not even before its child is reported.
        assert_eq!(monitored(&live), [9_003]);
        start(
            &mut live,
            9_007,
            9_006,
            &[
                "/nix/store/x-ah/bin/.ah-wrapped",
                "agent",
                "monitor",
                "--session=s",
            ],
        );
        assert_eq!(
            monitored(&live),
            [9_003],
            "the Nix-wrapped notification monitor waits by design too"
        );

        // The bootstrap now names the command `ah agent notifications`.
        start(
            &mut live,
            9_008,
            AGENT,
            &[
                "/bin/zsh",
                "-c",
                "AH_SESSION_ID=s ah agent notifications --session=s",
            ],
        );
        // Its command string runs the notification channel, so the wrapper
        // is never a command, not even before its child is reported.
        assert_eq!(monitored(&live), [9_003]);
        start(
            &mut live,
            9_009,
            9_008,
            &["/usr/local/bin/ah", "agent", "notifications", "--session=s"],
        );
        assert_eq!(
            monitored(&live),
            [9_003],
            "the notification channel waits by design under its new name"
        );
    }

    /// On macOS `/bin/zsh` runs untraced (it has no drop-in replacement), so
    /// the `ah agent monitor` that Claude Code's `Monitor` tool starts in a
    /// `zsh -c` wrapper is never reported: only the wrapper's start is, from
    /// the agent's spawn hook. Evidence bundle 6141108e (m4, 2026-12-10)
    /// recorded that wrapper concluded stalled after five minutes. The
    /// wrapper is told from its command string at its start, and never
    /// monitored.
    #[test]
    #[serial_test::parallel(env)]
    fn test_an_untraced_shell_running_the_notification_monitor_is_never_monitored() {
        let mut live = scripted(
            Some(HOST),
            8,
            &[(AGENT, HOST), (9_101, AGENT), (9_102, AGENT)],
        );
        start(
            &mut live,
            AGENT,
            HOST,
            &["/usr/local/bin/node", "claude.js"],
        );
        start(
            &mut live,
            9_101,
            AGENT,
            &[
                "/bin/zsh",
                "-c",
                r#"source /Users/zahary/.claude/shell-snapshots/snapshot-zsh-1796875673600-ozih1j.sh 2>/dev/null || true && setopt NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_EQUALS 2>/dev/null || true && { \builtin unalias -- 'which'; \builtin unset -f -- 'which'; } >/dev/null 2>&1 || true && { \builtin unalias -- 'unsetenv'; \builtin unset -f -- 'unsetenv'; } >/dev/null 2>&1 || true && eval 'AH_SESSION_ID=5fc96621-f580-4e9c-a984-aa223ec5617f /nix/store/6jw9z5w8bi4nrky972b2h1smx6zgkbjj-agent-harbor-cli-0.6.23/bin/.ah-wrapped agent monitor '"'"'--session=5fc96621-f580-4e9c-a984-aa223ec5617f'"'"' '"'"'--database=/Users/zahary/Library/Application Support/agent-harbor/daemon.sqlite'"'"'' < /dev/null && pwd -P >| /tmp/claude-1dd1-cwd"#,
            ],
        );
        // A command the same agent runs the same way is still monitored.
        start(&mut live, 9_102, AGENT, &["/bin/zsh", "-c", "sleep 600"]);
        assert_eq!(
            monitored(&live),
            [9_102],
            "the notification monitor's wrapper waits by design; its child is never reported"
        );
    }

    /// The same behind the prelude Claude Code 2.1.358 runs before every
    /// command, which starts programs of its own (`command_selection.rs`
    /// describes the fixture). Another command behind it is still monitored.
    #[test]
    #[serial_test::parallel(env)]
    fn test_the_notification_monitor_behind_claude_codes_prelude_is_never_monitored() {
        let prelude = include_str!(
            "../../../ah-command-trace-proto/tests/fixtures/claude-code-shell-prelude.txt"
        )
        .trim_end();
        let shell = |command: &str| {
            format!("{prelude} && eval '{command}' < /dev/null && pwd -P >| /tmp/claude-1-cwd")
        };
        let mut live = scripted(
            Some(HOST),
            8,
            &[(AGENT, HOST), (9_101, AGENT), (9_102, AGENT)],
        );
        start(
            &mut live,
            AGENT,
            HOST,
            &["/usr/local/bin/node", "claude.js"],
        );
        let channel = shell("ah agent notifications --session=s");
        start(&mut live, 9_101, AGENT, &["/bin/zsh", "-c", &channel]);
        let command = shell("sleep 600");
        start(&mut live, 9_102, AGENT, &["/bin/zsh", "-c", &command]);
        assert_eq!(monitored(&live), [9_102]);
    }

    /// Without an agent host (a synthetic feed) every command-string shell is
    /// a command.
    #[test]
    #[serial_test::parallel(env)]
    fn without_a_host_every_command_string_shell_is_a_command() {
        let mut live = scripted(None, 8, &[(9_101, 1), (9_102, 9_101)]);
        start(&mut live, 9_101, 1, &["/usr/local/bin/npx", "server"]);
        start(&mut live, 9_102, 9_101, &["/bin/sh", "-c", "server"]);
        assert_eq!(monitored(&live), [9_102]);
    }

    /// A real `sh -c` process (in its own group), torn down with what it
    /// started when dropped or when the test process is sent a termination
    /// signal (see `ah_test_process_tree`).
    #[cfg(unix)]
    struct Shell {
        _tree: ah_test_process_tree::ProcessTree,
        pid: u32,
    }

    #[cfg(unix)]
    impl Shell {
        fn spawn() -> Self {
            Self::running("sleep 600; :")
        }

        /// A real `sh -c <script>`.
        fn running(script: &str) -> Self {
            let mut tree = ah_test_process_tree::ProcessTree::new("live_anti_halting");
            let pid = tree
                .spawn(
                    std::process::Command::new("/bin/sh")
                        .args(["-c", script])
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null()),
                )
                .expect("spawn sh")
                .id();
            Self { _tree: tree, pid }
        }

        fn pid(&self) -> u32 {
            self.pid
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
    #[serial_test::parallel(env)]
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

    /// `ReportsEnd`: a process that stopped reporting while it goes on makes
    /// its command's output unknown until it reports again, judged by the
    /// messages' timestamps (`specs/Agent-Anti-Halting.md`, "Output
    /// unknown"; `specs/Command-Execution-Tracing.md` § 10, "The last
    /// report"). Real processes, the real engine, and the inputs the bridge
    /// makes of real requests.
    #[cfg(unix)]
    mod reports_end {
        use super::*;
        use ah_command_trace_proto::{
            CommandChunk, CommandStart, FileWrite, REPORTS_END_SECCOMP_FILTER, ReportsEnd,
            command_id_for_pid,
        };

        /// The command-trace clock: nanoseconds since the Unix epoch.
        fn now_ns() -> u64 {
            let since = SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("the clock is past the epoch");
            u64::try_from(since.as_nanos()).expect("nanoseconds fit")
        }

        /// Feed `request` as the bridge does ([`LiveAntiHaltingInput::observe`]).
        fn feed(live: &mut LiveCommands, request: &Request) {
            live.handle(LiveInput::of_request(request).expect("the monitor takes it"));
        }

        fn start_of(pid: u32, ppid: u32, at: u64, script: &str) -> Request {
            Request::CommandStart(CommandStart {
                command_id: command_id_for_pid(pid),
                pid,
                ppid,
                cwd: b"/".to_vec(),
                executable: b"/bin/sh".to_vec(),
                args: ["sh", "-c", script].iter().map(|word| word.as_bytes().to_vec()).collect(),
                env: Vec::new(),
                start_time_ns: at,
            })
        }

        /// An image no process of these tests runs, so a record naming it
        /// is never taken for a vfork child's (one running its parent's
        /// image).
        const FILTERED_IMAGE: &str = "/nonexistent/libexec/filtered-image";

        fn reports_end(pid: u32, ppid: u32, at: u64) -> Request {
            reports_end_running(pid, ppid, at, FILTERED_IMAGE)
        }

        /// The record of `pid` stopping while it runs `executable`.
        fn reports_end_running(pid: u32, ppid: u32, at: u64, executable: &str) -> Request {
            Request::ReportsEnd(ReportsEnd {
                command_id: command_id_for_pid(pid),
                pid,
                ppid,
                executable: executable.as_bytes().to_vec(),
                cause: REPORTS_END_SECCOMP_FILTER,
                timestamp_ns: at,
            })
        }

        fn end_of(pid: u32) -> Request {
            Request::CommandEnd(ah_command_trace_proto::CommandEnd {
                command_id: command_id_for_pid(pid),
                exit_code: 0,
                signal: 0,
                end_time_ns: now_ns(),
            })
        }

        /// The processes of `pid`'s tree below it, once there are `count`
        /// (the shell has forked them), as the monitor's inspector reads them.
        fn descendants(
            live: &LiveCommands,
            pid: u32,
            count: usize,
        ) -> Vec<ah_proc_inspect::ProcessInfo> {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let below: Vec<_> = live
                    .engine
                    .inspector()
                    .get_process_tree(pid)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|process| process.pid != pid)
                    .collect();
                if below.len() >= count {
                    return below;
                }
                assert!(
                    Instant::now() < deadline,
                    "{pid} forked {count} processes: {below:?}"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        /// The one process of `processes` whose parent is `ppid`.
        fn child_of(processes: &[ah_proc_inspect::ProcessInfo], ppid: u32) -> u32 {
            let children: Vec<u32> = processes
                .iter()
                .filter(|process| process.ppid == ppid)
                .map(|process| process.pid)
                .collect();
            assert_eq!(children.len(), 1, "one child of {ppid}: {processes:?}");
            children[0]
        }

        /// Kill one process of a test's tree, by its pid.
        fn kill(pid: u32) {
            let pid = libc::pid_t::try_from(pid).expect("a pid");
            // SAFETY: kill(2) has no memory preconditions; the pid is a
            // process this test started and read back from its tree.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }

        /// Until `done` holds or 10 s pass, run the monitor's checks.
        fn check_until(live: &mut LiveCommands, done: impl Fn(&LiveCommands) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done(live) && Instant::now() < deadline {
                live.check();
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        fn chunk(pid: u32, at: u64, data: &[u8]) -> Request {
            Request::CommandChunk(CommandChunk {
                command_id: command_id_for_pid(pid),
                stream_type: STDOUT_STREAM,
                sequence_no: 0,
                data: data.to_vec(),
                pty_offset: None,
                timestamp_ns: at,
            })
        }

        fn file_write(pid: u32, at: u64) -> Request {
            Request::FileWrite(FileWrite {
                command_id: command_id_for_pid(pid),
                path: b"/work/out.o".to_vec(),
                bytes_written: 4096,
                is_create: false,
                timestamp_ns: at,
            })
        }

        /// Ten milliseconds, the tolerance for a late output or file write.
        const TOLERANCE: u64 = LATE_REPORT_TOLERANCE_NS;

        /// A monitor of one real `sh -c <script>` command started by this
        /// process, with `config`.
        fn monitoring(config: AntiHaltingConfig, script: &str) -> (LiveCommands, Shell) {
            let setup = LiveAntiHaltingSetup::new(config, "ses_reports_end").with_max_commands(4);
            let mut live = LiveCommands::new(setup, Arc::new(AtomicUsize::new(0)));
            let shell = Shell::running(script);
            feed(
                &mut live,
                &start_of(shell.pid(), std::process::id(), now_ns(), script),
            );
            assert!(
                live.commands.contains_key(&u64::from(shell.pid())),
                "the shell is a monitored command"
            );
            (live, shell)
        }

        fn output_unknown(live: &LiveCommands, shell: &Shell) -> bool {
            live.commands[&u64::from(shell.pid())].monitor.output_unknown()
        }

        /// A chunk written before the reports stopped can arrive after the
        /// record, and be stamped a little after it: it counts as output,
        /// and the output stays unknown. Only one stamped more than 10 ms
        /// after the record shows the process reporting again.
        #[test]
        #[serial_test::parallel(env)]
        fn a_late_chunk_after_the_record_counts_and_leaves_the_output_unknown() {
            let (mut live, shell) = monitoring(AntiHaltingConfig::default(), "sleep 600; :");
            let pid = shell.pid();
            let mark = now_ns();
            feed(&mut live, &reports_end(pid, std::process::id(), mark));
            assert!(
                output_unknown(&live, &shell),
                "the record makes the output unknown"
            );

            feed(&mut live, &chunk(pid, mark - 1_000, b"late"));
            feed(&mut live, &chunk(pid, mark + TOLERANCE, b"also late"));
            assert!(
                output_unknown(&live, &shell),
                "a chunk stamped up to 10 ms after the record is a late arrival"
            );
            assert_eq!(
                live.session_output_bytes, 13,
                "late chunks still count as output"
            );

            feed(&mut live, &chunk(pid, mark + TOLERANCE + 1, b"again"));
            assert!(
                !output_unknown(&live, &shell),
                "a chunk stamped more than 10 ms after the record is the process reporting again"
            );
            assert_eq!(
                live.commands[&u64::from(pid)].monitor.recent_output().as_deref(),
                Some("again"),
                "the output from before is dropped, and the chunk that ended the state is kept"
            );
        }

        /// A child forked without an exec never reports a start of its own:
        /// its `ppid` places it in its parent's command. Once it has ended
        /// (its end reported) or is gone (none reported), it no longer makes
        /// that output unknown. A process placed in no monitored command
        /// makes no command's output unknown.
        #[test]
        #[serial_test::parallel(env)]
        fn a_forked_child_known_only_through_its_parent() {
            let (mut live, shell) = monitoring(
                AntiHaltingConfig::default(),
                "sleep 600 & sleep 600 & wait; sleep 600",
            );
            let stranger = Shell::spawn();
            feed(
                &mut live,
                &reports_end(stranger.pid(), std::process::id(), now_ns()),
            );
            assert!(
                !output_unknown(&live, &shell),
                "a process of no monitored command changes nothing"
            );

            // Live processes the monitor never saw start: the forked children.
            let children = descendants(&live, shell.pid(), 2);
            let (ended, gone) = (children[0].pid, children[1].pid);
            feed(&mut live, &reports_end(ended, shell.pid(), now_ns()));
            assert!(
                output_unknown(&live, &shell),
                "the child is placed by its ppid"
            );
            feed(&mut live, &end_of(ended));
            assert!(
                !output_unknown(&live, &shell),
                "a child whose end was reported no longer makes the output unknown"
            );

            feed(&mut live, &reports_end(gone, shell.pid(), now_ns()));
            assert!(output_unknown(&live, &shell));
            kill(gone);
            check_until(&mut live, |live| !output_unknown(live, &shell));
            assert!(
                !output_unknown(&live, &shell),
                "a silent child that is gone no longer makes the output unknown"
            );
            assert!(
                live.commands.contains_key(&u64::from(shell.pid())),
                "still monitored"
            );
        }

        /// The command a silent process belongs to is kept from its record:
        /// a child placed only through its parent stays placed once its
        /// parent's end is reported, while it runs on.
        #[test]
        #[serial_test::parallel(env)]
        fn a_silent_child_stays_placed_after_its_parent_ends() {
            // The shell outlives its job, so that ending the job ends no command.
            let script = "sh -c 'sleep 600; :' & wait; sleep 600";
            let (mut live, shell) = monitoring(AntiHaltingConfig::default(), script);
            let below = descendants(&live, shell.pid(), 2);
            let parent = child_of(&below, shell.pid());
            let child = child_of(&below, parent);
            feed(
                &mut live,
                &start_of(parent, shell.pid(), now_ns(), "sh -c 'sleep 600; :'"),
            );
            feed(&mut live, &reports_end(child, parent, now_ns()));
            assert!(output_unknown(&live, &shell), "placed through its parent");
            feed(&mut live, &end_of(parent));
            live.check();
            assert!(
                output_unknown(&live, &shell),
                "the parent's end does not take the child's silence away"
            );
        }

        /// Forked children inherit a process's silence and send no record,
        /// and so do theirs: the whole subtree below the silent process is
        /// taken as silent while it lives, so its exit does not end the state
        /// while they run on. Once they are gone too, the output is known.
        #[test]
        #[serial_test::parallel(env)]
        fn children_of_a_silent_process_stay_silent_after_it_exits() {
            // The shell outlives its job, so that ending the job ends no
            // command. Below the silent shell: a shell, and its `sleep`.
            let script = r#"sh -c 'sh -c "sleep 600; :"; :' & wait; sleep 600"#;
            let (mut live, shell) = monitoring(AntiHaltingConfig::default(), script);
            let below = descendants(&live, shell.pid(), 3);
            let silent = child_of(&below, shell.pid());
            let child = child_of(&below, silent);
            let grandchild = child_of(&below, child);
            feed(&mut live, &reports_end(silent, shell.pid(), now_ns()));
            assert!(output_unknown(&live, &shell));
            // A check while the silent process lives finds its subtree.
            live.check();
            assert!(
                live.silent.contains_key(&child) && live.silent.contains_key(&grandchild),
                "the child and the grandchild inherit the silence"
            );
            kill(silent);
            check_until(&mut live, |live| !live.silent.contains_key(&silent));
            assert!(
                !live.silent.contains_key(&silent),
                "the exited process is forgotten"
            );
            assert!(
                output_unknown(&live, &shell),
                "its descendants, which inherited the silence, still run"
            );
            kill(grandchild);
            kill(child);
            check_until(&mut live, |live| !output_unknown(live, &shell));
            assert!(!output_unknown(&live, &shell));
        }

        /// A child that reported its own start stops the walk below its silent
        /// parent, but it can fall silent of its own and fork a child that
        /// inherits that. Its own walk takes that child, so the output stays
        /// unknown after both silent processes have exited while it runs on.
        #[test]
        #[serial_test::parallel(env)]
        fn a_silent_child_below_a_silent_parent_passes_its_silence_on() {
            // The shell outlives its job. Below it: the silent shell, a
            // shell that reports its start, and that shell's `sleep`.
            let script = r#"sh -c 'sh -c "sleep 600; :"; :' & wait; sleep 600"#;
            let (mut live, shell) = monitoring(AntiHaltingConfig::default(), script);
            let below = descendants(&live, shell.pid(), 3);
            let parent = child_of(&below, shell.pid());
            let child = child_of(&below, parent);
            let grandchild = child_of(&below, child);
            // Both shells report their start, as a process that execs does.
            // Without the parent's, the child would be placed as a command
            // of its own instead of in the shell's tree.
            feed(
                &mut live,
                &start_of(parent, shell.pid(), now_ns(), r#"sh -c "sleep 600; :"; :"#),
            );
            feed(
                &mut live,
                &start_of(child, parent, now_ns(), "sleep 600; :"),
            );
            feed(&mut live, &reports_end(parent, shell.pid(), now_ns()));
            feed(&mut live, &reports_end(child, parent, now_ns()));
            live.check();
            assert!(
                live.silent.contains_key(&grandchild),
                "the silent child's own walk takes its child"
            );
            kill(child);
            check_until(&mut live, |live| !live.silent.contains_key(&child));
            // With its child gone the parent runs its last builtin and exits.
            check_until(&mut live, |live| !live.silent.contains_key(&parent));
            assert!(
                !live.silent.contains_key(&child) && !live.silent.contains_key(&parent),
                "both silent processes are gone"
            );
            assert!(
                output_unknown(&live, &shell),
                "the grandchild, which inherited the child's silence, still runs"
            );
            kill(grandchild);
            check_until(&mut live, |live| !output_unknown(live, &shell));
            assert!(!output_unknown(&live, &shell));
        }

        /// After `vfork` parent and child share memory, and with it the
        /// silence: a record from a process running its parent's image (as a
        /// vfork child does before its exec) makes the parent silent too, and
        /// the parent's state outlives the child's end until it reports
        /// again. A child running an image of its own leaves its parent as it
        /// is.
        #[test]
        #[serial_test::parallel(env)]
        fn a_child_running_its_parents_image_silences_the_parent_too() {
            // The shell outlives its job, so that ending the job ends no command.
            let script = "sh -c 'sleep 600; :' & wait; sleep 600";
            let (mut live, shell) = monitoring(AntiHaltingConfig::default(), script);
            let below = descendants(&live, shell.pid(), 2);
            let parent = child_of(&below, shell.pid());
            let child = child_of(&below, parent);
            let parent_image = live
                .engine
                .inspector()
                .get_process_info(parent)
                .expect("the parent")
                .exe
                .to_string_lossy()
                .into_owned();

            feed(&mut live, &reports_end(child, parent, now_ns()));
            assert!(
                !live.silent.contains_key(&parent),
                "a child with an image of its own: the parent is not silent"
            );
            feed(&mut live, &end_of(child));
            assert!(!output_unknown(&live, &shell));

            let mark = now_ns();
            feed(
                &mut live,
                &reports_end_running(child, parent, mark, &parent_image),
            );
            assert!(live.silent.contains_key(&parent), "the parent may share it");
            feed(&mut live, &end_of(child));
            assert!(
                output_unknown(&live, &shell),
                "the parent's silence outlives the child's end"
            );
            feed(&mut live, &chunk(parent, mark + TOLERANCE + 1, b"back\n"));
            assert!(!output_unknown(&live, &shell), "the parent reports again");
        }

        /// A silence spreads only to the processes that share it: below a
        /// silent process, a child that reported its own start did not
        /// inherit it, nor did anything below that child; a child that never
        /// reported did, until it reports again, and is then not taken again.
        #[test]
        #[serial_test::parallel(env)]
        fn a_silence_does_not_spread_past_the_processes_that_report() {
            // The silent shell forks `sleep` (a child that never reports) and
            // a shell that reports its start, which forks a `sleep` of its own.
            let script = r#"sh -c 'sleep 600 & sh -c "sleep 600; :"; :' & wait; sleep 600"#;
            let (mut live, shell) = monitoring(AntiHaltingConfig::default(), script);
            let (silent, forked, reporting, below_reporting) = {
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    let below = descendants(&live, shell.pid(), 4);
                    let silent = child_of(&below, shell.pid());
                    let image =
                        |pid: u32| below.iter().find(|p| p.pid == pid).map(|p| p.exe.clone());
                    let children: Vec<u32> =
                        below.iter().filter(|p| p.ppid == silent).map(|p| p.pid).collect();
                    // Settled once one child has exec'ed `sleep` and the
                    // other is the inner shell with its own child.
                    let (shells, others): (Vec<u32>, Vec<u32>) =
                        children.into_iter().partition(|&pid| image(pid) == image(silent));
                    if let ([reporting], [forked]) = (shells.as_slice(), others.as_slice()) {
                        if below.iter().any(|p| p.ppid == *reporting) {
                            break (silent, *forked, *reporting, child_of(&below, *reporting));
                        }
                    }
                    assert!(Instant::now() < deadline, "the tree settles: {below:?}");
                    std::thread::sleep(Duration::from_millis(20));
                }
            };
            // The silent shell's start comes first, so that the start below it
            // is placed in the same command and not taken for a command of its
            // own, which nothing spreads into anyway.
            feed(&mut live, &start_of(silent, shell.pid(), now_ns(), "sh"));
            feed(
                &mut live,
                &start_of(reporting, silent, now_ns(), "sleep 600; :"),
            );
            assert!(
                !live.commands.contains_key(&u64::from(reporting)),
                "the reporting child is no command's root"
            );
            let mark = now_ns();
            feed(&mut live, &reports_end(silent, shell.pid(), mark));
            live.check();
            assert!(
                live.silent.contains_key(&forked),
                "a child that never reported inherits it"
            );
            assert!(
                !live.silent.contains_key(&reporting),
                "a child that reported its own start does not"
            );
            assert!(
                !live.silent.contains_key(&below_reporting),
                "nor does anything below that child"
            );

            feed(&mut live, &chunk(forked, mark + TOLERANCE + 1, b"x"));
            assert!(
                !live.silent.contains_key(&forked),
                "the child reports again"
            );
            live.check();
            assert!(
                !live.silent.contains_key(&forked),
                "a child that reported again is not taken again"
            );
            assert!(
                output_unknown(&live, &shell),
                "the silent shell itself still is"
            );
        }

        /// Two commands of one agent: the first command's root stops
        /// reporting while it runs the agent's image (as a vfork child of the
        /// agent would), and then the agent itself stops reporting. Neither
        /// reaches the second command: the agent is in no command's tree, so
        /// the parent rule leaves it alone, and a command's root reports for
        /// itself, so no silence above it is taken into it.
        #[test]
        #[serial_test::parallel(env)]
        fn the_silence_of_one_command_does_not_reach_another_of_the_same_agent() {
            let setup = LiveAntiHaltingSetup::new(AntiHaltingConfig::default(), "ses_two_commands")
                .with_max_commands(4);
            let mut live = LiveCommands::new(setup, Arc::new(AtomicUsize::new(0)));
            let script = "sleep 600; :";
            let (first, second) = (Shell::running(script), Shell::running(script));
            for shell in [&first, &second] {
                feed(
                    &mut live,
                    &start_of(shell.pid(), std::process::id(), now_ns(), script),
                );
                assert!(live.commands.contains_key(&u64::from(shell.pid())));
            }
            // This test process stands for the agent that started both.
            let agent = live
                .engine
                .inspector()
                .get_process_info(std::process::id())
                .expect("this process");
            let agent_image = agent.exe.to_string_lossy().into_owned();

            feed(
                &mut live,
                &reports_end_running(first.pid(), agent.pid, now_ns(), &agent_image),
            );
            assert!(output_unknown(&live, &first));
            assert!(
                !live.silent.contains_key(&agent.pid),
                "the agent is in no command's tree: the parent rule leaves it alone"
            );

            feed(&mut live, &reports_end(agent.pid, agent.ppid, now_ns()));
            live.check();
            assert!(
                !live.silent.contains_key(&second.pid()),
                "the agent's silence is not taken into a command"
            );
            assert!(!output_unknown(&live, &second));
            assert!(
                output_unknown(&live, &first),
                "the first command's own silence holds"
            );
        }

        /// Output that is still seen counts while the output is unknown: one
        /// process stopped reporting (a silent helper), and another prints
        /// steadily with no CPU to speak of. Its deadline is extended, as it
        /// was before the helper went silent, and it is never concluded.
        #[test]
        #[serial_test::parallel(env)]
        fn a_silent_helper_beside_a_process_that_prints_is_not_a_stall() {
            let mut log =
                TakeoverLog::new("a_silent_helper_beside_a_process_that_prints_is_not_a_stall");
            let evidence = tempfile::tempdir().expect("evidence dir");
            let (mut live, shell) =
                monitoring(deadline_config(evidence.path()), "sleep 600 & wait");
            let helper = child_of(&descendants(&live, shell.pid(), 1), shell.pid());
            feed(&mut live, &reports_end(helper, shell.pid(), now_ns()));
            assert!(output_unknown(&live, &shell));
            let key = u64::from(shell.pid());
            let extensions = |live: &LiveCommands| {
                live.commands[&key].monitor.extension_count().unwrap_or_default()
            };
            let until = Instant::now() + Duration::from_secs(12);
            while Instant::now() < until && extensions(&live) < 2 {
                feed(
                    &mut live,
                    &chunk(shell.pid(), now_ns(), b"compiling module\n"),
                );
                live.check();
                assert!(
                    live.commands[&key].monitor.concluded().is_none(),
                    "a command whose output is still seen is never concluded stalled: {log}"
                );
                std::thread::sleep(Duration::from_millis(25));
            }
            log.line(format!("extensions: {}", extensions(&live)));
            assert!(output_unknown(&live, &shell), "{log}");
            assert!(extensions(&live) >= 2, "extended twice: {log}");
        }

        /// The kernel refused the filter: the process goes on reporting, and
        /// its first file write stamped after the tolerance ends the state;
        /// output after that is known output.
        #[test]
        #[serial_test::parallel(env)]
        fn a_refused_filter_then_normal_reports_make_the_output_known() {
            let (mut live, shell) = monitoring(AntiHaltingConfig::default(), "sleep 600; :");
            let pid = shell.pid();
            let mark = now_ns();
            feed(&mut live, &reports_end(pid, std::process::id(), mark));
            feed(&mut live, &file_write(pid, mark + TOLERANCE / 2));
            assert!(
                output_unknown(&live, &shell),
                "a write within 10 ms is a late arrival"
            );
            feed(&mut live, &file_write(pid, mark + 2 * TOLERANCE));
            assert!(!output_unknown(&live, &shell), "the process reports again");
            feed(&mut live, &chunk(pid, mark + 3 * TOLERANCE, b"building\n"));
            assert!(!output_unknown(&live, &shell));
        }

        /// A start never ends the state: a `posix_spawn` parent reports its
        /// child's start after the spawn returns, so it can be stamped after
        /// the child's own record, and the message does not say who sent it.
        /// The process's own output after that does end it.
        #[test]
        #[serial_test::parallel(env)]
        fn a_start_stamped_after_the_record_does_not_end_it() {
            let script = "sleep 600; :";
            let (mut live, shell) = monitoring(AntiHaltingConfig::default(), script);
            let pid = shell.pid();
            let mark = now_ns();
            feed(&mut live, &reports_end(pid, std::process::id(), mark));
            feed(
                &mut live,
                &start_of(pid, std::process::id(), mark + 50_000_000, script),
            );
            assert!(
                output_unknown(&live, &shell),
                "a start 50 ms after the record is no report of the process's own"
            );
            feed(&mut live, &chunk(pid, mark + 60_000_000, b"ready\n"));
            assert!(!output_unknown(&live, &shell));
        }

        /// A record whose parent is not the process's parent here is about
        /// another process (a PID namespace), and one stamped well before
        /// the process started is about an earlier process under the pid:
        /// neither changes anything.
        #[test]
        #[serial_test::parallel(env)]
        fn a_record_about_another_process_under_the_pid_changes_nothing() {
            let (mut live, shell) = monitoring(AntiHaltingConfig::default(), "sleep 600; :");
            let pid = shell.pid();
            feed(
                &mut live,
                &reports_end(pid, std::process::id() + 1, now_ns()),
            );
            assert!(!output_unknown(&live, &shell), "another parent");
            let a_minute_ago = now_ns() - 60_000_000_000;
            feed(
                &mut live,
                &reports_end(pid, std::process::id(), a_minute_ago),
            );
            assert!(!output_unknown(&live, &shell), "before the process started");
            feed(&mut live, &reports_end(pid, std::process::id(), now_ns()));
            assert!(
                output_unknown(&live, &shell),
                "the control: this process's own"
            );
        }

        /// Short deadlines with extensions to spare, and evidence on disk.
        fn deadline_config(evidence: &Path) -> AntiHaltingConfig {
            AntiHaltingConfig::default()
                .with_initial_timeout(Duration::from_millis(200))
                .with_max_timeout_extensions(50)
                .with_extension_increment(Duration::from_millis(300))
                .with_evidence_dir(evidence)
        }

        /// A quiet tree with unknown output that keeps working passes its
        /// deadlines and is extended, never concluded: the missing output is
        /// not read as no output.
        ///
        /// The work is `yes` writing to `/dev/null`: one thread, a full core,
        /// a write call after another, and never a wait, the case a command
        /// that computes and prints is in once its reports end. The test
        /// first checks that the Linux sampler sees that thread's read and
        /// write calls with its CPU (busy calls). A loop whose calls are no
        /// reads or writes (`while :; do : > /dev/null; done`, the first
        /// version of this test, makes only `open`, `dup2` and `close`) shows
        /// none, and neither did a count of blocking waits, as it never
        /// waits. Extensions are counted by the monitor itself.
        #[test]
        #[serial_test::parallel(env)]
        fn a_quiet_working_tree_with_unknown_output_is_not_a_stall() {
            let mut log =
                TakeoverLog::new("a_quiet_working_tree_with_unknown_output_is_not_a_stall");
            let evidence = tempfile::tempdir().expect("evidence dir");
            let (mut live, shell) =
                monitoring(deadline_config(evidence.path()), "exec yes > /dev/null");
            #[cfg(target_os = "linux")]
            {
                use ah_hang_diag::progress::linux::LinuxProgressSampler;
                use ah_hang_diag::progress::{
                    ProgressSampler as _, ProgressWindow, ScoringConfig, works_while_output_unknown,
                };
                let sampler = LinuxProgressSampler::new();
                let sample = || {
                    let mut sample = sampler.sample(shell.pid()).expect("the command");
                    sample.output_unknown = true;
                    sample
                };
                // Sampled every 400 ms until an interval shows the work, for
                // up to 10 s: a loaded host may leave `yes` little CPU in one.
                let mut window = ProgressWindow::new(ScoringConfig::default());
                window.push(sample());
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    std::thread::sleep(Duration::from_millis(400));
                    window.push(sample());
                    if works_while_output_unknown(&window) || Instant::now() >= deadline {
                        break;
                    }
                }
                log.line(format!("the last interval: {:?}", window.latest_delta()));
                assert!(
                    works_while_output_unknown(&window),
                    "the Linux sampler sees busy calls: {log}"
                );
            }
            feed(
                &mut live,
                &reports_end(shell.pid(), std::process::id(), now_ns()),
            );
            let key = u64::from(shell.pid());
            let extensions = |live: &LiveCommands| {
                live.commands[&key].monitor.extension_count().unwrap_or_default()
            };
            let until = Instant::now() + Duration::from_secs(12);
            while Instant::now() < until && extensions(&live) < 2 {
                live.check();
                assert!(
                    live.commands[&key].monitor.concluded().is_none(),
                    "a working tree is never concluded stalled: {log}"
                );
                std::thread::sleep(Duration::from_millis(25));
            }
            log.line(format!("extensions: {}", extensions(&live)));
            assert!(output_unknown(&live, &shell), "{log}");
            assert!(
                extensions(&live) >= 2,
                "the working tree's deadline was extended twice: {log}"
            );
        }

        /// The same with no activity at all is still a stall, concluded from
        /// the other signals, and its evidence says the output is unknown,
        /// never that the command printed 0 bytes.
        #[test]
        #[serial_test::parallel(env)]
        fn a_tree_with_unknown_output_and_no_activity_is_still_a_stall() {
            let mut log =
                TakeoverLog::new("a_tree_with_unknown_output_and_no_activity_is_still_a_stall");
            let evidence = tempfile::tempdir().expect("evidence dir");
            let (mut live, shell) = monitoring(deadline_config(evidence.path()), "sleep 600; :");
            feed(
                &mut live,
                &reports_end(shell.pid(), std::process::id(), now_ns()),
            );
            let key = u64::from(shell.pid());
            let until = Instant::now() + Duration::from_secs(30);
            while live.commands[&key].monitor.concluded().is_none() && Instant::now() < until {
                live.check();
                std::thread::sleep(Duration::from_millis(25));
            }
            let conclusion =
                live.commands[&key].monitor.concluded().cloned().unwrap_or_else(|| {
                    panic!("a tree with no activity is concluded stalled: {log}")
                });
            let path = conclusion.bundle_path.expect("the bundle was persisted");
            let bundle: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).expect("read the bundle"))
                    .expect("the bundle is JSON");
            log.line(serde_json::to_string_pretty(&bundle).unwrap_or_default());
            assert_eq!(
                bundle["progress"]["output_unknown"],
                serde_json::Value::Bool(true),
                "the progress evidence says the output is unknown: {log}"
            );
            let reasons = bundle["degradation_reasons"].as_array().cloned().unwrap_or_default();
            assert!(
                reasons
                    .iter()
                    .any(|reason| reason.as_str().is_some_and(|r| r.starts_with("output unknown"))),
                "the bundle names why its output is unknown: {log}"
            );
            drop(shell);
        }
    }

    /// The agent's own successful file edits are file writes; failed ones,
    /// reads and commands are not, and an edit is reported once, at its
    /// result.
    /// What [`AgentActivityReader`] makes of an agent's own session events.
    ///
    /// The counterpart of
    /// `agent_file_writes_are_successful_file_writing_tool_calls` for the
    /// reader M12 added: every tool call is one model round trip, a read is
    /// reported only once its call **succeeded** and named a path, and a
    /// human's message is a fresh start for both detectors.
    #[test]
    #[serial_test::parallel(env)]
    fn agent_activity_is_tool_calls_successful_reads_and_the_humans_turns() {
        use crate::session_watchers::SessionEntryType;
        let use_of =
            |tool: &str, id: Option<&str>, args: serde_json::Value| SessionEntryType::ToolUse {
                tool_name: tool.to_string(),
                tool_id: id.map(ToString::to_string),
                args,
            };
        let result_of = |id: &str, is_error: bool| SessionEntryType::ToolResult {
            tool_id: id.to_string(),
            content: String::new(),
            is_error,
        };
        let mut reader = AgentActivityReader::default();

        // A read-tool call is a tool call now and a read when it succeeds.
        assert_eq!(
            reader.observe(&use_of(
                "Read",
                Some("t1"),
                serde_json::json!({"file_path": "/r/a.rs"})
            )),
            vec![AgentActivity::ToolCall],
            "a tool use is one model round trip, and not yet a read"
        );
        assert_eq!(
            reader.observe(&result_of("t1", false)),
            vec![AgentActivity::FileRead("/r/a.rs".to_string())]
        );
        assert!(
            reader.observe(&result_of("t1", false)).is_empty(),
            "reported once"
        );

        // A failed read read nothing.
        reader.observe(&use_of(
            "read_file",
            Some("t2"),
            serde_json::json!({"absolute_path": "/r/b.rs"}),
        ));
        assert!(
            reader.observe(&result_of("t2", true)).is_empty(),
            "a failed read read nothing"
        );

        // A call with no tool id cannot be matched to its result, so it is
        // a tool call and never a read — never a read of the *wrong* file.
        assert_eq!(
            reader.observe(&use_of(
                "Read",
                None,
                serde_json::json!({"file_path": "/r/c.rs"})
            )),
            vec![AgentActivity::ToolCall]
        );
        assert!(
            reader.observe(&result_of("t-missing", false)).is_empty(),
            "nothing was remembered for a call with no id"
        );

        // A write, a shell command and a path-less call are tool calls and
        // nothing more.
        for (tool, args) in [
            ("Edit", serde_json::json!({"file_path": "/r/a.rs"})),
            ("Bash", serde_json::json!({"command": "ls"})),
            ("Read", serde_json::json!({})),
        ] {
            reader.observe(&use_of(tool, Some("tx"), args));
            assert!(
                reader.observe(&result_of("tx", false)).is_empty(),
                "{tool} is not a read"
            );
        }

        // A human's message is a fresh start; the agent's own messages and
        // the session header are not activity at all.
        assert_eq!(
            reader.observe(&SessionEntryType::UserMessage {
                content: "try something else".to_string()
            }),
            vec![AgentActivity::UserTurn]
        );
        for quiet in [
            SessionEntryType::AgentMessage {
                content: "thinking".to_string(),
                is_thinking: true,
            },
            SessionEntryType::SessionHeader {
                session_id: "s".to_string(),
                cwd: "/w".to_string(),
                metadata: serde_json::Value::Null,
            },
            SessionEntryType::Unknown {
                description: "?".to_string(),
            },
        ] {
            assert!(
                reader.observe(&quiet).is_empty(),
                "{quiet:?} is not activity"
            );
        }
    }

    /// The command-tool spellings are the ones the watched agents emit (the
    /// table on [`command_run`]), each with the argument its command is in,
    /// and every such call is a tool call **and** a command run; a tool that
    /// does not run commands, or a command tool call that names none, is
    /// only a tool call.
    #[test]
    #[serial_test::parallel(env)]
    fn the_command_tool_spellings_are_the_ones_the_watchers_emit() {
        use crate::session_watchers::SessionEntryType;
        let mut reader = AgentActivityReader::default();
        let mut observe = |tool: &str, args: serde_json::Value| {
            reader.observe(&SessionEntryType::ToolUse {
                tool_name: tool.to_string(),
                tool_id: Some("t".to_string()),
                args,
            })
        };
        for (tool, args, command) in [
            // Claude Code, and Codex's shell calls as its watcher maps them.
            (
                "Bash",
                serde_json::json!({"command": "ssh m4 true"}),
                "ssh m4 true",
            ),
            // opencode.
            ("bash", serde_json::json!({"command": "ls"}), "ls"),
            // Codex's unified exec.
            (
                "exec_command",
                serde_json::json!({"cmd": "cargo build"}),
                "cargo build",
            ),
            // Codex's `shell_command`, and its older `shell` function's
            // argument vector.
            (
                "shell_command",
                serde_json::json!({"command": "git status"}),
                "git status",
            ),
            (
                "shell",
                serde_json::json!({"command": ["bash", "-lc", "echo a b"]}),
                "bash -lc 'echo a b'",
            ),
            // Gemini CLI and Qwen Code.
            (
                "run_shell_command",
                serde_json::json!({"command": "npm test"}),
                "npm test",
            ),
            // Goose.
            (
                "developer__shell",
                serde_json::json!({"command": "printf 4"}),
                "printf 4",
            ),
            // AntiGravity.
            (
                "run_command",
                serde_json::json!({"CommandLine": "ls"}),
                "ls",
            ),
        ] {
            assert_eq!(
                observe(tool, args),
                vec![
                    AgentActivity::ToolCall,
                    AgentActivity::CommandRun(command.to_string())
                ],
                "{tool} runs a command"
            );
        }
        for (tool, args) in [
            ("Read", serde_json::json!({"file_path": "/r/a.rs"})),
            (
                "Edit",
                serde_json::json!({"file_path": "/r/a.rs", "command": "x"}),
            ),
            ("Glob", serde_json::json!({"pattern": "**/*.rs"})),
            ("Bash", serde_json::json!({})),
            ("Bash", serde_json::json!({"command": "  "})),
            ("shell", serde_json::json!({"command": []})),
        ] {
            assert_eq!(
                observe(tool, args.clone()),
                vec![AgentActivity::ToolCall],
                "{tool} {args} runs no command"
            );
        }
    }

    /// The read-tool spellings are the ones the watched agents emit, and an
    /// **overloaded** editor tool is a read only when its `command` says so.
    ///
    /// Each spelling is pinned to where it is seen in this repository (the
    /// table on [`reads_files`]). Goose's `developer__text_editor` is the
    /// case the M12 review named: one tool name for view, write,
    /// str_replace and insert, so taking the name alone for a read would
    /// count every Goose edit as a read — and turn the read-before-edit
    /// shape into a `read_loop`, the very false positive B1 fixes.
    #[test]
    #[serial_test::parallel(env)]
    fn the_read_tool_spellings_are_the_ones_the_watchers_emit() {
        // Claude Code and Codex (`session_watchers/{claude_code,codex}.rs`).
        assert!(reads_files("Read"));
        // opencode (`session_watchers/opencode.rs`).
        assert!(reads_files("read"));
        // Gemini CLI and Qwen Code (`session_watchers/gemini.rs`, whose
        // format Qwen shares).
        assert!(reads_files("read_file"));
        assert!(reads_files("read_many_files"));
        // The normalized vocabulary `libah-expected-events-notifier` uses.
        assert!(reads_files("file_read"));
        // The bare forms older Goose releases and several MCP servers
        // register (`llm-api-proxy/src/scenario/tool_profiles.rs`).
        assert!(reads_files("view"));
        assert!(reads_files("view_file"));
        // ACP's own file-reading method (`fs/read_text_file`), which an
        // agent may expose under that name.
        assert!(reads_files("read_text_file"));
        // Notebooks, beside Claude Code's `NotebookEdit`.
        assert!(reads_files("NotebookRead"));
        // Case and separators do not matter.
        assert!(reads_files("ReadFile") && reads_files("readfile") && reads_files("READ_FILE"));

        // Not readers.
        for writer in [
            "Write",
            "Edit",
            "MultiEdit",
            "apply_patch",
            "Bash",
            "run_shell_command",
        ] {
            assert!(!reads_files(writer), "{writer} is not a read tool");
        }
        // And no entry matches nothing: the dead `filered` spelling the
        // review found is gone, and `fileread` is the one that is real.
        assert!(reads_files("fileread") && !reads_files("filered"));

        // The overloaded editors, by `command`.
        for editor in [
            "developer__text_editor",
            "str_replace_editor",
            "text_editor",
        ] {
            assert!(!reads_files(editor), "{editor} is not a plain reader");
            assert!(is_overloaded_editor(editor), "{editor} is overloaded");
            assert_eq!(
                read_target(
                    editor,
                    &serde_json::json!({"command": "view", "path": "/r/a.rs"})
                )
                .as_deref(),
                Some("/r/a.rs"),
                "{editor} with command=view is a read"
            );
            for command in ["write", "str_replace", "insert", "undo_edit"] {
                assert_eq!(
                    read_target(
                        editor,
                        &serde_json::json!({"command": command, "path": "/r/a.rs"})
                    ),
                    None,
                    "{editor} with command={command} is not a read"
                );
            }
            assert_eq!(
                read_target(editor, &serde_json::json!({"path": "/r/a.rs"})),
                None,
                "{editor} with no command says nothing"
            );
        }
    }

    /// Where a read-tool call keeps its path, in the spellings the agents
    /// use, and what it means when there is none.
    #[test]
    #[serial_test::parallel(env)]
    fn a_reads_path_is_taken_from_the_argument_the_agent_used() {
        for key in [
            "file_path",
            "path",
            "filename",
            "absolute_path",
            "notebook_path",
            "target_file",
        ] {
            assert_eq!(
                read_path(&serde_json::json!({ key: "/r/a.rs" })).as_deref(),
                Some("/r/a.rs"),
                "{key} names the file"
            );
        }
        assert_eq!(read_path(&serde_json::json!({})), None);
        assert_eq!(
            read_path(&serde_json::json!({"file_path": ""})),
            None,
            "an empty path names nothing"
        );
        assert_eq!(
            read_path(&serde_json::json!({"pattern": "*.rs"})),
            None,
            "a glob is not a path"
        );
    }

    /// Which commands the loop detector counts as **test runs**.
    ///
    /// The claims the milestone makes, tested: matched on the command's
    /// words rather than as a substring, so a build with a `testing`
    /// feature is not a test run; the subcommand is matched among the
    /// program's own words, so `cargo --quiet test` and `just -f X test`
    /// are test runs however the options are spelled; and the program has
    /// to be in a program position, so `echo cargo test` is not one while
    /// `bash -c 'cargo test'` is.
    #[test]
    #[serial_test::parallel(env)]
    fn a_test_run_is_recognised_by_the_commands_own_words() {
        for command in [
            "cargo test -p auth",
            "cargo --quiet test",
            "cargo nextest run -p auth",
            "just test",
            "just -f /w/justfile test",
            "pytest tests/",
            "/usr/bin/pytest -x",
            "npm test",
            "go test ./...",
            "jest --watch=false",
            "dotnet test",
            "make check",
            "bash -c 'cargo test'",
        ] {
            assert!(is_test_command(command), "{command} runs tests");
        }
        for command in [
            "cargo build --features testing",
            "cargo build",
            "grep -r test .",
            "echo cargo test",
            "ls tests",
            "cargo run --bin tester",
            "",
        ] {
            assert!(!is_test_command(command), "{command} does not run tests");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    /// The agents' own reports of a command they left running in the
    /// background, read from their native session entries: Claude Code's
    /// output file (each way a Bash command reaches the background), Gemini
    /// CLI's pid, Codex's unified-exec session still running for its call's
    /// `cmd`. A result that does not say so — a finished command, a Codex
    /// result with an exit code (also one whose own output quotes the
    /// header), another tool — reports nothing; and each agent's wording is
    /// read only in that agent's results, so it names nothing quoted in
    /// another agent's, or in an agent whose wording was not read at all.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_background_launches_are_read_from_tool_results() {
        use crate::session_watchers::SessionEntryType;
        use ah_core::AgentType;
        let result = |id: &str, content: &str| SessionEntryType::ToolResult {
            tool_id: id.to_string(),
            content: content.to_string(),
            is_error: false,
        };
        let exec = |id: &str, command: &str| SessionEntryType::ToolUse {
            tool_name: "exec_command".into(),
            tool_id: Some(id.into()),
            args: serde_json::json!({"cmd": command, "yield_time_ms": 10000}),
        };
        let output = "/private/tmp/claude-501/-work/3f2a/tasks/b8iywycgd.output";
        let mut claude = AgentBackgroundLaunches::for_agent(&AgentType::ClaudeCode);
        for (index, text) in [
            format!(
                "Command running in background with ID: b8iywycgd. Output is being written to: \
                 {output}. You will be notified when it completes."
            ),
            format!(
                "Command did not complete within its 120s timeout and was moved to the background \
                 (ID: b8iywycgd). Output is being written to: {output}. To check interim output, \
                 use Read on that file path."
            ),
            format!(
                "Command was manually backgrounded by user with ID: b8iywycgd. Output is being \
                 written to: {output}"
            ),
            format!(
                "Command was moved to the background (ID: b8iywycgd) so that a message that \
                 arrived while it was running can reach you; it was not interrupted. Output is \
                 being written to: {output}."
            ),
            // 2.1.311 on: a background sub-agent's foreground command moved to
            // the background at its cap.
            format!(
                "Command was moved to the background (ID: b8iywycgd) after running for 180s. \
                 Output is being written to: {output}. You will be notified when it completes."
            ),
            format!(
                "Output is being written to {output}; use Read on that path for interim output."
            ),
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(
                claude.observe(&result(&format!("c{index}"), text)),
                Some(BackgroundLaunch::OutputFile(PathBuf::from(output))),
                "{text}"
            );
        }
        let mut gemini = AgentBackgroundLaunches::for_agent(&AgentType::Gemini);
        assert_eq!(
            gemini.observe(&result(
                "g1",
                "Command is running in background. PID: 48213. Initial output:\nlistening"
            )),
            Some(BackgroundLaunch::Pid(48_213))
        );
        assert_eq!(
            gemini.observe(&result(
                "g2",
                "Command moved to background (PID: 48214). Output hidden. Press Ctrl+B to view."
            )),
            Some(BackgroundLaunch::Pid(48_214))
        );
        let mut codex = AgentBackgroundLaunches::for_agent(&AgentType::Codex);
        codex.observe(&exec("x1", "cargo build --release"));
        assert_eq!(
            codex.observe(&result(
                "x1",
                "Chunk ID: 1\nWall time: 10.0021 seconds\nProcess running with session ID 7\nOutput:\n   Compiling"
            )),
            Some(BackgroundLaunch::CommandString("cargo build --release".into()))
        );

        // Nothing left running: nothing reported.
        codex.observe(&exec("x2", "true"));
        assert_eq!(
            codex.observe(&result(
                "x2",
                "Wall time: 0.0100 seconds\nProcess exited with code 0\nOutput:\n"
            )),
            None
        );
        // A finished command whose own output quotes the header: only the
        // header is read.
        codex.observe(&exec("x3", "cat notes.txt"));
        assert_eq!(
            codex.observe(&result(
                "x3",
                "Wall time: 0.0100 seconds\nProcess exited with code 0\nOutput:\nProcess running \
                 with session ID 7\n"
            )),
            None
        );
        assert_eq!(
            codex.observe(&result("unknown", "Process running with session ID 9")),
            None,
            "a result without its call's command"
        );
        assert_eq!(
            claude.observe(&result(
                "c9",
                "total 0\ndrwxr-xr-x  2 user staff 64 Oct 18 09:00 ."
            )),
            None
        );

        // Each agent's wording, only in its own results.
        let claude_says = format!(
            "Command running in background with ID: b1. Output is being written to: {output}."
        );
        let gemini_says = "Command is running in background. PID: 48213.";
        assert_eq!(gemini.observe(&result("g9", &claude_says)), None);
        codex.observe(&exec("x9", "npm run dev"));
        assert_eq!(codex.observe(&result("x9", &claude_says)), None);
        assert_eq!(claude.observe(&result("c8", gemini_says)), None);
        for agent in [
            AgentType::Qwen,
            AgentType::Goose,
            AgentType::Unknown("frobnicator".into()),
        ] {
            let mut other = AgentBackgroundLaunches::for_agent(&agent);
            for text in [claude_says.as_str(), gemini_says] {
                assert_eq!(
                    other.observe(&result("o1", text)),
                    None,
                    "{agent:?}: {text}"
                );
            }
        }
        let mut unnamed = AgentBackgroundLaunches::default();
        assert_eq!(unnamed.observe(&result("u1", &claude_says)), None);

        // The command string never reaches the log.
        assert!(
            !BackgroundLaunch::CommandString("deploy --token=s3cret".into())
                .describe()
                .contains("s3cret")
        );
    }

    /// Claude Code's Bash-tool shells report the agent and the exact version
    /// running them (`AI_AGENT=claude-code_<version with dashes>_agent`);
    /// anything else reports nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_command_reports_its_agent_and_version() {
        let env = |entries: &[&str]| -> Vec<Vec<u8>> {
            entries.iter().map(|entry| entry.as_bytes().to_vec()).collect()
        };
        assert_eq!(
            ReportedAgent::from_env(&env(&["PATH=/bin", "AI_AGENT=claude-code_2-1-272_agent"])),
            Some(ReportedAgent {
                agent: "claude_code",
                version: "2.1.272".into(),
            })
        );
        assert_eq!(
            ReportedAgent::from_env(&env(&["AI_AGENT=claude-code_2-2-0-beta-1_agent"]))
                .map(|reported| reported.version),
            Some("2.2.0-beta.1".into())
        );
        for unreported in [
            &[][..],
            &["AI_AGENT=claude-code_latest_agent"][..],
            &["AI_AGENT=claude-code_2-1_agent"][..],
            &["AI_AGENT=gemini-cli_0-64-0"][..],
            &["NOT_AI_AGENT=claude-code_2-1-272_agent"][..],
        ] {
            assert_eq!(
                ReportedAgent::from_env(&env(unreported)),
                None,
                "{unreported:?}"
            );
        }
        // Its report of a command left running in the background is read only
        // at a version that wording was verified for.
        let reports_at = |version: &str| {
            ReportedAgent {
                agent: "claude_code",
                version: version.into(),
            }
            .background_reports_verified()
        };
        assert!(
            reports_at("2.1.140")
                && reports_at("2.1.272")
                && reports_at("2.1.300")
                && reports_at("2.1.312")
                && reports_at("2.1.322")
        );
        assert!(!reports_at("2.1.139") && !reports_at("2.1.323") && !reports_at("2.x"));
        let verified = ReportedAgent {
            agent: "claude_code",
            version: "2.1.272".into(),
        }
        .foreground_delivery();
        assert!(!verified.acts_during_foreground_command);
        assert!(
            verified.basis.contains("claude_code 2.1.272"),
            "{}",
            verified.basis
        );
    }

    /// A Claude Code command the agent left in the background is never taken
    /// over: its stall goes to the queue. Two shapes seen in use
    /// (`issues/2026-11-06-anti-halt-detaches-a-claude-code-run-in-background-command-the-agent-already-backgrounded.org`,
    /// amendment 2026-12-18):
    ///
    /// * **Relayed.** Under the takeover transport the shim starts
    ///   `ah-command-relay` in the command's place. The relay keeps the
    ///   descriptors Claude Code gave the command, its standard output being
    ///   the task's output file, and forks a keeper. The keeper copies them to
    ///   descriptors 10 and up, puts `/dev/null` on its own 0–2
    ///   (`ah-command-relay` `keeper.rs`, `plan`), and starts the shell on a
    ///   pipe of its own (`stdio.rs`: "a regular file becomes a pipe").
    ///   Observed with Claude Code 2.1.322 under `ah` 0.6.26 on Linux: relay
    ///   fd 1 → `…/tasks/b7y51v3l6.output`, keeper fd 1 → `/dev/null`, shell
    ///   fd 1 → `pipe:[…]`; another listing of the same shape showed the
    ///   keeper's copies on descriptors 11 and 12. The report names the shell
    ///   through the relay's standard output.
    /// * **Claude Code 2.1.322**, the dev shell's pin since cffd334524,
    ///   whose Bash tool reports a backgrounded command
    ///   in the same words as 2.1.312; reported through a symbolic link to
    ///   the directory the command's descriptor names (macOS's `/tmp` is a
    ///   link to `/private/tmp`).
    ///
    /// Negative controls, each still foreground: a version the wording was
    /// not verified for; a shell whose plain parent sits under a relay that
    /// has the reported file as its standard output (only the relay standing
    /// in for the command counts, not one further up); and a relayed shell
    /// whose keeper holds the reported file only among its other descriptors
    /// while its relay's standard output is another file (a leaked
    /// descriptor names nothing).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_claude_code_background_report_names_a_relayed_command_and_2_1_322() {
        use ah_command_trace_server::anti_halting::{ProcessTimeoutMode, ProcessTimeoutSettings};
        use ah_hang_diag::engine::LevelFindings;
        use ah_hang_diag::{BlockedCategory, Classification, DiagnosticLevel, EngineConfig};
        use ah_proc_inspect::{FdInfo, FdType};

        const SESSION: &str = "ses_bg_reports";
        // A relayed command at a verified version: relay → keeper → shell.
        const RELAY: u32 = 7_001;
        const KEEPER: u32 = 7_002;
        const RELAYED: u32 = 7_003;
        // An unrelayed command at 2.1.322.
        const CURRENT: u32 = 7_004;
        // A version the wording was not verified for.
        const UNVERIFIED: u32 = 7_005;
        // A shell under a plain parent under a relay.
        const UNDER_A_PLAIN_PARENT: u32 = 7_006;
        const PLAIN_PARENT: u32 = 7_007;
        const OUTER_RELAY: u32 = 7_008;
        // A relayed shell whose keeper holds the reported file as a leaked
        // descriptor while its relay's standard output is its own file.
        const LEAKED_RELAY: u32 = 7_009;
        const LEAKED_KEEPER: u32 = 7_010;
        const LEAKED: u32 = 7_011;
        const RELAYED_OUTPUT: &str = "/private/tmp/claude-501/-work/ebf2/tasks/b7y51v3l6.output";
        const UNVERIFIED_OUTPUT: &str = "/private/tmp/claude-501/-work/ebf2/tasks/bq9.output";
        const OUTER_OUTPUT: &str = "/private/tmp/claude-501/-work/ebf2/tasks/bq8.output";
        const LEAKED_OWN_OUTPUT: &str = "/private/tmp/claude-501/-work/ebf2/tasks/bq7.output";
        const LEAKED_OUTPUT: &str = "/private/tmp/claude-501/-work/ebf2/tasks/b9hn4u8ge.output";
        let commands = [RELAYED, CURRENT, UNVERIFIED, UNDER_A_PLAIN_PARENT, LEAKED];
        let agent = std::process::id();

        // CURRENT's output file is real, and reported through a link to its
        // directory.
        let scratch = tempfile::tempdir().expect("scratch dir");
        let tasks = scratch.path().join("tasks");
        std::fs::create_dir(&tasks).expect("tasks dir");
        let current_output = tasks.join("b2msyt4xi.output");
        std::fs::write(&current_output, b"").expect("output file");
        let linked = scratch.path().join("linked");
        std::os::unix::fs::symlink(&tasks, &linked).expect("link to the tasks dir");
        let current_reported = linked.join("b2msyt4xi.output");

        let relay_argv = [
            "/nix/store/x-agent-harbor-cli/bin/ah-command-relay",
            "--exec",
            "/bin/zsh",
            "--",
            "/bin/zsh",
            "-c",
            "cargo test",
        ];
        let fd = |number: u32, fd_type: FdType, path: &str| FdInfo {
            fd: number,
            fd_type,
            path: Some(path.into()),
            socket_info: None,
        };
        // A keeper: /dev/null on 0–2, the agent's descriptors copied high.
        let keeper_fds = |held: &str| {
            vec![
                fd(0, FdType::File, "/dev/null"),
                fd(1, FdType::File, "/dev/null"),
                fd(2, FdType::File, "/dev/null"),
                fd(11, FdType::File, held),
                fd(12, FdType::File, held),
            ]
        };
        let backend = commands.iter().fold(
            ah_hang_diag::engine::mock::MockBackend::new()
                .with_process_command(RELAY, agent, relay_argv[0], &relay_argv)
                .with_process_command(KEEPER, RELAY, relay_argv[0], &relay_argv)
                .with_process_command(OUTER_RELAY, agent, relay_argv[0], &relay_argv)
                .with_process_command(PLAIN_PARENT, OUTER_RELAY, "/bin/bash", &["bash", "-c", "x"])
                .with_process_command(LEAKED_RELAY, agent, relay_argv[0], &relay_argv)
                .with_process_command(LEAKED_KEEPER, LEAKED_RELAY, relay_argv[0], &relay_argv),
            |backend, pid| {
                let parent = match *pid {
                    RELAYED => KEEPER,
                    UNDER_A_PLAIN_PARENT => PLAIN_PARENT,
                    LEAKED => LEAKED_KEEPER,
                    _ => agent,
                };
                backend.with_process(*pid, parent, "zsh").with_level(
                    *pid,
                    DiagnosticLevel::L1,
                    LevelFindings::classified(Classification::new(
                        BlockedCategory::WaitingForEvent,
                        0.8,
                    )),
                    Duration::ZERO,
                )
            },
        );
        let backend = backend
            .with_fds(RELAY, vec![fd(1, FdType::File, RELAYED_OUTPUT)])
            .with_fds(KEEPER, keeper_fds(RELAYED_OUTPUT))
            .with_fds(RELAYED, vec![fd(1, FdType::Pipe, "pipe:[79289072]")])
            .with_fds(
                CURRENT,
                vec![fd(1, FdType::File, &current_output.to_string_lossy())],
            )
            .with_fds(UNVERIFIED, vec![fd(1, FdType::File, UNVERIFIED_OUTPUT)])
            .with_fds(OUTER_RELAY, vec![fd(1, FdType::File, OUTER_OUTPUT)])
            .with_fds(PLAIN_PARENT, vec![fd(1, FdType::Pipe, "pipe:[2]")])
            .with_fds(UNDER_A_PLAIN_PARENT, vec![fd(1, FdType::Pipe, "pipe:[1]")])
            .with_fds(LEAKED_RELAY, vec![fd(1, FdType::File, LEAKED_OWN_OUTPUT)])
            .with_fds(LEAKED_KEEPER, keeper_fds(LEAKED_OUTPUT))
            .with_fds(LEAKED, vec![fd(1, FdType::Pipe, "pipe:[75530210]")]);
        let engine = Arc::new(HangDiagnosticEngine::new(
            Arc::new(backend),
            EngineConfig::default(),
        ));
        let evidence = tempfile::tempdir().expect("evidence dir");
        let config = AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(5))
            .with_progress_aware(false)
            .with_max_timeout_extensions(0)
            .with_evidence_dir(evidence.path())
            .with_process_timeouts(
                ProcessTimeoutSettings {
                    mode: ProcessTimeoutMode::Auto,
                    ..ProcessTimeoutSettings::default()
                }
                .validated()
                .0,
            );
        let setup = LiveAntiHaltingSetup::new(config, SESSION).with_engine(engine);
        let mut live = LiveCommands::new(setup, Arc::new(AtomicUsize::new(0)));

        let bytes = |words: &[&str]| -> Vec<Vec<u8>> {
            words.iter().map(|word| word.as_bytes().to_vec()).collect()
        };
        let start = |live: &mut LiveCommands, pid: u32, ppid: u32, version: &str| {
            let argv = ["/bin/zsh", "-c", "cargo test"];
            let env = [format!("AI_AGENT=claude-code_{version}_agent")];
            let env: Vec<&str> = env.iter().map(String::as_str).collect();
            let marks = StartMarks::read(&bytes(&argv), &bytes(&env), ppid);
            live.started(u64::from(pid), pid, ppid, argv[0], &args(&argv), marks);
        };
        start(&mut live, RELAYED, KEEPER, "2-1-312");
        start(&mut live, CURRENT, agent, "2-1-322");
        start(&mut live, UNVERIFIED, agent, "2-1-139");
        start(&mut live, UNDER_A_PLAIN_PARENT, PLAIN_PARENT, "2-1-312");
        start(&mut live, LEAKED, LEAKED_KEEPER, "2-1-312");
        assert_eq!(monitored(&live), commands.to_vec());
        for output in [
            PathBuf::from(RELAYED_OUTPUT),
            current_reported,
            PathBuf::from(UNVERIFIED_OUTPUT),
            PathBuf::from(OUTER_OUTPUT),
            PathBuf::from(LEAKED_OUTPUT),
        ] {
            live.background_launched(BackgroundLaunch::OutputFile(output));
        }

        std::thread::sleep(Duration::from_millis(20));
        let deadline = Instant::now() + Duration::from_secs(10);
        while live.commands.values().any(|command| command.monitor.concluded().is_none()) {
            assert!(Instant::now() < deadline, "every command is concluded");
            live.check();
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut wrong = Vec::new();
        for pid in commands {
            let command = &live.commands[&u64::from(pid)];
            let resolved = command.delivery.as_ref().expect("resolved");
            let (expected, why) = match pid {
                RELAYED => (
                    StallDelivery::Monitor,
                    "the relay standing in for it has the reported file as its standard output",
                ),
                CURRENT => (
                    StallDelivery::Monitor,
                    "Claude Code 2.1.322's report is read, through a link",
                ),
                UNVERIFIED => (
                    StallDelivery::InBand,
                    "an unverified version's report is not read",
                ),
                UNDER_A_PLAIN_PARENT => (
                    StallDelivery::InBand,
                    "a relay above a plain parent does not stand in for the command",
                ),
                _ => (
                    StallDelivery::InBand,
                    "a keeper's leaked copy of another command's file names nothing",
                ),
            };
            let concluded = command.monitor.concluded().expect("concluded").delivery;
            if resolved.delivery != expected || concluded != expected {
                wrong.push(format!(
                    "pid {pid}: {why}: expected {expected:?}, resolved {:?} ({}), concluded \
                     {concluded:?}",
                    resolved.delivery, resolved.reason
                ));
            } else if expected == StallDelivery::Monitor
                && !resolved.reason.contains("background (")
            {
                wrong.push(format!(
                    "pid {pid}: the reason names no report: {}",
                    resolved.reason
                ));
            }
        }
        live.finish().await;
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// M11 at the live layer: each command's stall is delivered as
    /// `[anti_halting.process_timeouts]` resolves for **it** — `mode =
    /// "auto"` against the capability record of the agent and version the
    /// command itself reports (Claude Code 2.1.272: `auto_background`), or the
    /// recorded agent's (unknown here: `auto_background`); and against whether
    /// the agent reported it left running in the background, by pid, by
    /// output file, by command string — also when the report arrives before
    /// the command's start — which makes it `monitor`. The conclusion records
    /// the delivery. An in-band conclusion, whose takeover is phase 2, is still
    /// published on the queue through the phase-1 fallback, exactly once;
    /// every command then gets its backoff reminder, replacing its line, and
    /// session end retracts them.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_live_monitor_resolves_each_commands_delivery_and_reminds() {
        use ah_command_trace_server::anti_halting::{
            ManualClock, ProcessTimeoutMode, ProcessTimeoutSettings,
        };
        use ah_hang_diag::engine::LevelFindings;
        use ah_hang_diag::{BlockedCategory, Classification, DiagnosticLevel, EngineConfig};
        use ah_notification_routing::{
            AdmissionAllowlist, AgentEventQueue, AgentSessionProgress, AntiHaltingChannel,
            NO_EVENT_SEEN, NotificationStore, PROCESS_TIMEOUT, STALL_CONCLUDED,
            register_anti_halting_producer,
        };

        const ORG: &str = "org-m11";
        const SESSION: &str = "ses_m11_live";
        const CLAUDE: u32 = 6_001;
        const BY_PID: u32 = 6_002;
        const BY_COMMAND: u32 = 6_003;
        const BY_OUTPUT: u32 = 6_004;
        const REPORTED_FIRST: u32 = 6_005;
        const UNVERIFIED_OUTPUT: u32 = 6_006;
        const OUTPUT: &str = "/private/tmp/claude-501/-work/3f2a/tasks/bq1.output";
        const OUTPUT_UNVERIFIED: &str = "/private/tmp/claude-501/-work/3f2a/tasks/bq2.output";
        let pids = [
            CLAUDE,
            BY_PID,
            BY_COMMAND,
            BY_OUTPUT,
            REPORTED_FIRST,
            UNVERIFIED_OUTPUT,
        ];
        let parent = std::process::id();

        let directory = tempfile::tempdir().expect("queue dir");
        let store = NotificationStore::open_at_url(&format!(
            "sqlite:{}",
            directory.path().join("queue.sqlite").display()
        ))
        .await
        .expect("open the session queue");
        let mut allowlist = AdmissionAllowlist::new();
        register_anti_halting_producer(&mut allowlist);
        let queue = AgentEventQueue::new(store.pool().clone(), allowlist);
        let channel = AntiHaltingChannel::new(
            AgentSessionProgress::new(queue.clone(), "recorder:m11"),
            ORG,
            SESSION,
            SESSION,
        );
        let backend = pids.iter().fold(
            ah_hang_diag::engine::mock::MockBackend::new(),
            |backend, pid| {
                backend.with_process(*pid, parent, "zsh").with_level(
                    *pid,
                    DiagnosticLevel::L1,
                    LevelFindings::classified(Classification::new(
                        BlockedCategory::Interactive,
                        0.95,
                    )),
                    Duration::ZERO,
                )
            },
        );
        let stdout_to = |path: &str| {
            vec![ah_proc_inspect::FdInfo {
                fd: 1,
                fd_type: ah_proc_inspect::FdType::File,
                path: Some(path.into()),
                socket_info: None,
            }]
        };
        let backend = backend
            .with_fds(BY_OUTPUT, stdout_to(OUTPUT))
            .with_fds(UNVERIFIED_OUTPUT, stdout_to(OUTPUT_UNVERIFIED));
        let engine = Arc::new(HangDiagnosticEngine::new(
            Arc::new(backend),
            EngineConfig::default(),
        ));
        let evidence = tempfile::tempdir().expect("evidence dir");
        let clock = ManualClock::new();
        let config = AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(5))
            .with_progress_aware(false)
            .with_max_timeout_extensions(0)
            .with_evidence_dir(evidence.path())
            .with_process_timeouts(
                ProcessTimeoutSettings {
                    mode: ProcessTimeoutMode::Auto,
                    ..ProcessTimeoutSettings::default()
                }
                .validated()
                .0,
            );
        let setup = LiveAntiHaltingSetup::new(config, SESSION)
            .with_channel(channel)
            .with_engine(engine)
            .with_clock(Arc::new(clock.clone()));
        let mut live = LiveCommands::new(setup, Arc::new(AtomicUsize::new(0)));

        let bytes = |words: &[&str]| -> Vec<Vec<u8>> {
            words.iter().map(|word| word.as_bytes().to_vec()).collect()
        };
        let start = |live: &mut LiveCommands, pid: u32, argv: &[&str], env: &[&str]| {
            let marks = StartMarks::read(&bytes(argv), &bytes(env), parent);
            live.started(u64::from(pid), pid, parent, argv[0], &args(argv), marks);
        };
        // Reported before its command started.
        live.background_launched(BackgroundLaunch::Pid(REPORTED_FIRST));
        start(
            &mut live,
            CLAUDE,
            &["/bin/zsh", "-c", "npm init"],
            &["AI_AGENT=claude-code_2-1-272_agent"],
        );
        start(&mut live, BY_PID, &["bash", "-c", "npm run dev"], &[]);
        start(&mut live, BY_COMMAND, &["zsh", "-lc", "cargo build"], &[]);
        start(
            &mut live,
            BY_OUTPUT,
            &["zsh", "-c", "pytest -x"],
            &["AI_AGENT=claude-code_2-1-272_agent"],
        );
        // Its output file is reported too, but at a version that wording was
        // not verified for: it stays foreground.
        start(
            &mut live,
            UNVERIFIED_OUTPUT,
            &["zsh", "-c", "pytest -k slow"],
            &["AI_AGENT=claude-code_2-1-139_agent"],
        );
        start(
            &mut live,
            REPORTED_FIRST,
            &["bash", "-c", "tail -f log"],
            &[],
        );
        assert_eq!(monitored(&live), pids.to_vec());
        live.background_launched(BackgroundLaunch::Pid(BY_PID));
        live.background_launched(BackgroundLaunch::CommandString("cargo build".into()));
        live.background_launched(BackgroundLaunch::OutputFile(PathBuf::from(OUTPUT)));
        live.background_launched(BackgroundLaunch::OutputFile(PathBuf::from(
            OUTPUT_UNVERIFIED,
        )));

        std::thread::sleep(Duration::from_millis(20));
        let deadline = Instant::now() + Duration::from_secs(10);
        while live.commands.values().any(|command| command.monitor.concluded().is_none()) {
            assert!(Instant::now() < deadline, "every command is concluded");
            live.check();
            std::thread::sleep(Duration::from_millis(5));
        }
        for pid in pids {
            let command = &live.commands[&u64::from(pid)];
            let concluded = command.monitor.concluded().expect("concluded");
            let resolved = command.delivery.as_ref().expect("resolved");
            let expected = if pid == CLAUDE || pid == UNVERIFIED_OUTPUT {
                StallDelivery::InBand
            } else {
                StallDelivery::Monitor
            };
            assert_eq!(concluded.delivery, expected, "pid {pid}: {resolved:?}");
            assert_eq!(resolved.delivery, expected, "pid {pid}");
            if pid == CLAUDE {
                assert_eq!(resolved.mode, ProcessTimeoutMode::AutoBackground);
                assert!(
                    resolved.reason.contains("claude_code 2.1.272"),
                    "the command's own agent and version decide: {}",
                    resolved.reason
                );
            } else if pid == UNVERIFIED_OUTPUT {
                assert!(
                    resolved.reason.contains("2.1.139")
                        && !resolved.reason.contains("background ("),
                    "an unverified version's report is not read: {}",
                    resolved.reason
                );
            } else {
                assert!(
                    resolved.reason.contains("background"),
                    "pid {pid}: {}",
                    resolved.reason
                );
            }
        }

        // Every conclusion reaches the queue once — the in-band one through
        // the phase-1 fallback.
        let events =
            eventually_events(&queue, ORG, SESSION, |events| events.len() >= pids.len()).await;
        let concluded: Vec<_> =
            events.iter().filter(|event| event.kind.as_str() == STALL_CONCLUDED).collect();
        assert_eq!(
            concluded.len(),
            pids.len(),
            "every conclusion reaches the queue once, the in-band one through the phase-1 \
             fallback: {events:#?}"
        );
        for pid in pids {
            assert_eq!(
                concluded
                    .iter()
                    .filter(|event| event.summary.contains(&format!("pid {pid} ")))
                    .count(),
                1,
                "pid {pid}: {events:#?}"
            );
        }

        // A minute on, every command is reminded about once: a fresh line
        // replacing its conclusion.
        clock.advance(Duration::from_secs(60));
        let deadline = Instant::now() + Duration::from_secs(10);
        while live
            .commands
            .values()
            .any(|command| command.monitor.reminders_sent() != Some(1))
        {
            assert!(Instant::now() < deadline, "every command is reminded about");
            live.check();
            std::thread::sleep(Duration::from_millis(5));
        }
        // Replaced, the conclusions are no longer handed out: the queue holds
        // one standing line per command, now each a reminder.
        let events = eventually_events(&queue, ORG, SESSION, |events| {
            events.iter().filter(|event| event.kind.as_str() == PROCESS_TIMEOUT).count()
                >= pids.len()
        })
        .await;
        let reminders: Vec<_> =
            events.iter().filter(|event| event.kind.as_str() == PROCESS_TIMEOUT).collect();
        assert_eq!(reminders.len(), pids.len(), "{events:#?}");
        for reminder in &reminders {
            let replaced = concluded
                .iter()
                .find(|conclusion| Some(conclusion.id) == reminder.supersedes)
                .unwrap_or_else(|| panic!("each reminder replaces a conclusion: {reminder:#?}"));
            assert_eq!(replaced.correlation_id, reminder.correlation_id);
        }
        let late = queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read");
        assert_eq!(
            late.len(),
            pids.len(),
            "a late reader sees only each command's latest entry: {late:#?}"
        );

        // Session end retracts every standing reminder.
        live.finish().await;
        let events = queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read");
        assert_eq!(
            events.iter().filter(|event| event.retracted).count(),
            pids.len(),
            "{events:#?}"
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.supersedes.is_some()
                    && !event.retracted
                    && event.source == ah_notification_routing::RETRACTION_SOURCE)
                .count(),
            pids.len(),
            "{events:#?}"
        );
    }

    /// Agent Notification Channel M12: the session's **behavioural**
    /// detectors — the agent loop detector and the thinking-stall detector —
    /// fed by a live session and publishing onto its notification queue.
    ///
    /// The layer is the real `LiveCommands` task with a real
    /// `AntiHaltingChannel` over a real `NotificationStore`, driven by the
    /// two real sources: the command-trace shim's reports (a command started
    /// and ended) and the agent's own native session events
    /// (`AgentActivityReader`'s tool calls, file reads and user turns). What
    /// it proves, for each detector:
    ///
    ///  * the conclusion reaches the session's queue **once**, however many
    ///    checks see the pattern still standing;
    ///  * it is **retracted** when the pattern stops — the agent is told
    ///    something else, or it writes a file;
    ///  * its summary names the closed-vocabulary pattern and the count, and
    ///    carries none of the text the agent assembled.
    /// RA-M4: a session with no command running, nothing taken over and
    /// nothing standing does not tick; an input, or a command, wakes it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_idle_session_runs_no_periodic_checks() {
        let evidence = tempfile::tempdir().expect("evidence dir");
        let config = AntiHaltingConfig::default()
            .with_sampling_interval(Duration::from_millis(20))
            .with_evidence_dir(evidence.path());
        let setup = LiveAntiHaltingSetup::new(config, "ses_idle_floor");
        let live = LiveCommands::new(setup, Arc::new(AtomicUsize::new(0)));
        let checks = Arc::clone(&live.checks_run);
        let (sender, receiver) = mpsc::unbounded_channel();
        let task = tokio::spawn(live.run(receiver));

        // The start-up check, then silence: 1 s is fifty sampling intervals.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let idle = checks.load(Ordering::Relaxed);
        assert!(idle <= 2, "an idle session ran {idle} checks in 1 s");

        // An input is checked promptly, once.
        sender
            .send(LiveInput::FileWrite {
                command_id: UNATTRIBUTED_COMMAND_ID,
                path: "a.txt".into(),
                bytes_written: 1,
                timestamp_ns: None,
            })
            .expect("send");
        tokio::time::sleep(Duration::from_millis(200)).await;
        let after_input = checks.load(Ordering::Relaxed);
        assert!(after_input > idle, "an input must be checked");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            checks.load(Ordering::Relaxed) <= after_input + 1,
            "the session kept ticking after its input was checked"
        );

        let (done, finished) = tokio::sync::oneshot::channel();
        sender.send(LiveInput::Shutdown(Some(done))).expect("send");
        let _ = finished.await;
        task.await.expect("task");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_loop_and_stall_detectors_publish_interventions_in_live_session() {
        use ah_hang_diag::EngineConfig;
        use ah_notification_routing::{
            AdmissionAllowlist, AgentEventQueue, AgentSessionProgress, AntiHaltingChannel,
            LOOP_DETECTED, NotificationStore, STALL_CONCLUDED, THINKING_STALL,
            register_anti_halting_producer,
        };

        const ORG: &str = "org-m12";
        const SESSION: &str = "ses_m12_behaviour";
        /// The one command the agent keeps running.
        const REPEATED: &str = "git status";
        const PIDS: [u32; 3] = [7_001, 7_002, 7_003];
        let parent = std::process::id();

        let directory = tempfile::tempdir().expect("queue dir");
        let store = NotificationStore::open_at_url(&format!(
            "sqlite:{}",
            directory.path().join("queue.sqlite").display()
        ))
        .await
        .expect("open the session queue");
        let mut allowlist = AdmissionAllowlist::new();
        register_anti_halting_producer(&mut allowlist);
        let queue = AgentEventQueue::new(store.pool().clone(), allowlist);
        let channel = AntiHaltingChannel::new(
            AgentSessionProgress::new(queue.clone(), "recorder:m12"),
            ORG,
            SESSION,
            SESSION,
        );
        let backend = PIDS.iter().fold(
            ah_hang_diag::engine::mock::MockBackend::new(),
            |backend, pid| backend.with_process(*pid, parent, "bash"),
        );
        let engine = Arc::new(HangDiagnosticEngine::new(
            Arc::new(backend),
            EngineConfig::default(),
        ));
        let evidence = tempfile::tempdir().expect("evidence dir");
        // The hang ladder must stay out of this: a deadline no command in
        // this test reaches, so the only thing that can publish is a
        // behavioural detector.
        let mut config = AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_secs(3_600))
            .with_evidence_dir(evidence.path())
            .with_loop_threshold(3)
            .with_stall_timeout(Duration::from_millis(50));
        // `warning_timeout` is also the window a stall needs **recent
        // activity** inside (`AntiHaltingMonitor::check_stall_detection`), so
        // it has to be longer than the wait below — otherwise the reads
        // would age out and the session would read as idle rather than
        // stuck, which is the rule working, not the detector failing.
        config.behaviour.stall_warning_timeout = Duration::from_secs(5);
        let setup = LiveAntiHaltingSetup::new(config, SESSION)
            .with_channel(channel)
            .with_engine(engine);
        let mut live = LiveCommands::new(setup, Arc::new(AtomicUsize::new(0)));

        // What the agent itself does reaches the detectors the way it does
        // in a real session: as the agent's **native session events**, read
        // by the same `AgentActivityReader` the recorder drives
        // (`ah-tui/src/record.rs`). The test never hands `LiveCommands` an
        // `AgentActivity` it made up; every one below is what the reader
        // made of an entry a session watcher emitted.
        let mut reader = AgentActivityReader::default();
        fn feed(
            live: &mut LiveCommands,
            reader: &mut AgentActivityReader,
            entry: &crate::session_watchers::SessionEntryType,
        ) {
            for activity in reader.observe(entry) {
                live.agent_activity(activity);
            }
        }
        let read_call = |id: &str, path: &str| crate::session_watchers::SessionEntryType::ToolUse {
            tool_name: "Read".to_string(),
            tool_id: Some(id.to_string()),
            args: serde_json::json!({ "file_path": path }),
        };
        let succeeded = |id: &str| crate::session_watchers::SessionEntryType::ToolResult {
            tool_id: id.to_string(),
            content: String::new(),
            is_error: false,
        };

        let bytes = |words: &[&str]| -> Vec<Vec<u8>> {
            words.iter().map(|word| word.as_bytes().to_vec()).collect()
        };
        // The agent runs the same command three times: three shim reports of
        // a command-string shell, each ending with the same failure.
        for pid in PIDS {
            let argv = ["bash", "-c", REPEATED];
            let marks = StartMarks::read(&bytes(&argv), &[], parent);
            live.started(u64::from(pid), pid, parent, argv[0], &args(&argv), marks);
            live.ended(u64::from(pid), Some(1), None);
        }

        // One check concludes the loop and publishes it.
        live.check();
        let events = eventually_events(&queue, ORG, SESSION, |events| {
            events.iter().any(|event| event.kind.as_str() == LOOP_DETECTED)
        })
        .await;
        let detected: Vec<_> =
            events.iter().filter(|event| event.kind.as_str() == LOOP_DETECTED).collect();
        assert_eq!(detected.len(), 1, "the loop is published once: {events:#?}");
        let line = detected[0];
        assert!(
            line.summary.contains("command_loop") && line.summary.contains("3 times"),
            "the summary names the pattern and the count: {line:#?}"
        );
        assert!(
            !line.summary.contains(REPEATED),
            "and never the command the agent assembled: {line:#?}"
        );
        assert_eq!(
            line.trust,
            ah_notification_routing::Trust::Substrate,
            "{line:#?}"
        );

        // Every further check sees the same pattern still standing and
        // publishes nothing more: the conclusion is one line, not one per
        // sampling interval.
        for _ in 0..5 {
            live.check();
        }
        let events = settled_events(&queue, ORG, SESSION).await;
        assert_eq!(
            events.iter().filter(|event| event.kind.as_str() == LOOP_DETECTED).count(),
            1,
            "a standing loop is never published twice: {events:#?}"
        );

        // A new instruction from the human ends the loop: the standing line
        // is retracted rather than left for the agent to read.
        feed(
            &mut live,
            &mut reader,
            &crate::session_watchers::SessionEntryType::UserMessage {
                content: "try something else".to_string(),
            },
        );
        let events = eventually_events(&queue, ORG, SESSION, |events| {
            events.iter().any(|event| event.retracted)
        })
        .await;
        let retracted = events
            .iter()
            .find(|event| event.retracted)
            .unwrap_or_else(|| panic!("the loop line is retracted: {events:#?}"));
        assert_eq!(retracted.id, line.id, "{events:#?}");
        assert!(
            events.iter().any(|event| event.supersedes == Some(line.id)),
            "a reader that already drained it is told: {events:#?}"
        );

        // The thinking-stall detector. The agent reads five files and makes
        // a few tool calls and changes nothing: a research loop.
        for index in 0..5 {
            // One read-tool call and its successful result: the reader makes
            // that a tool call now and a file read when it succeeds, which
            // is the pair the thinking-stall detector counts.
            let id = format!("tool-{index}");
            feed(
                &mut live,
                &mut reader,
                &read_call(&id, &format!("/work/src/file{index}.rs")),
            );
            feed(&mut live, &mut reader, &succeeded(&id));
        }
        // Past the stall timeout with no write, no output and no new command.
        tokio::time::sleep(Duration::from_millis(120)).await;
        live.check();
        let events = eventually_events(&queue, ORG, SESSION, |events| {
            events.iter().any(|event| event.kind.as_str() == THINKING_STALL)
        })
        .await;
        let stalls: Vec<_> =
            events.iter().filter(|event| event.kind.as_str() == THINKING_STALL).collect();
        assert_eq!(stalls.len(), 1, "the stall is published once: {events:#?}");
        let stall = stalls[0];
        assert!(
            stall.summary.contains("research_loop"),
            "the summary names the classification: {stall:#?}"
        );
        assert!(
            !stall.summary.contains("/work/src/"),
            "and never the paths the agent read: {stall:#?}"
        );
        for _ in 0..5 {
            live.check();
        }
        let events = settled_events(&queue, ORG, SESSION).await;
        assert_eq!(
            events.iter().filter(|event| event.kind.as_str() == THINKING_STALL).count(),
            1,
            "a standing thinking stall is never published twice: {events:#?}"
        );

        // The agent writes a file: meaningful progress, so the stall no
        // longer holds and its line is retracted.
        live.file_written(UNATTRIBUTED_COMMAND_ID, "/work/src/lib.rs", 42);
        live.check();
        let events = eventually_events(&queue, ORG, SESSION, |events| {
            events.iter().any(|event| event.supersedes == Some(stall.id))
        })
        .await;
        assert!(
            events.iter().any(|event| event.id == stall.id && event.retracted),
            "the thinking-stall line is retracted once the agent moves on: {events:#?}"
        );

        // Nothing the hang ladder owns was published: these two detectors
        // watch the agent, not a command.
        assert!(
            !events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED),
            "no command stalled in this session: {events:#?}"
        );
        live.finish().await;
    }

    /// The pace the two thinking-stall tests below keep, scaled down from
    /// the observed session's: `[anti_halting.thinking_stall]` defaults
    /// (`stall_timeout` 10 min, `warning_timeout` 5 min) become `STALL` and
    /// `WARNING`, and one step of the session — a tool call, roughly once
    /// a minute in the observed one — is `STEP`.
    ///
    /// The clock is the real one (the stall detector reads `Instant`), so
    /// the margins are what make these tests rather than races: `STEPS`
    /// steps run for well over twice `STALL`, and a step is a tenth of it,
    /// so only a scheduling pause longer than `STALL` between two steps
    /// could make a running session look stalled.
    const THINKING_STALL_STALL: Duration = Duration::from_millis(1_000);
    const THINKING_STALL_WARNING: Duration = Duration::from_millis(500);
    const THINKING_STALL_STEP: Duration = Duration::from_millis(100);
    const THINKING_STALL_STEPS: usize = 25;

    /// A live session's behavioural detectors over a real
    /// `AntiHaltingChannel` and a real SQLite `NotificationStore`, for the
    /// two thinking-stall tests below: the `LiveCommands` task, its queue,
    /// and the directories both live in.
    ///
    /// The `MockBackend` is the process inspector's: these tests start no
    /// process, and none of the shim's reports they make names one, so an
    /// inspector with no processes is the honest stand-in. Everything the
    /// detectors decide is the production code's.
    async fn thinking_stall_session(
        org: &str,
        session: &str,
    ) -> (
        LiveCommands,
        ah_notification_routing::AgentEventQueue,
        [tempfile::TempDir; 2],
    ) {
        use ah_hang_diag::EngineConfig;
        use ah_notification_routing::{
            AdmissionAllowlist, AgentEventQueue, AgentSessionProgress, AntiHaltingChannel,
            NotificationStore, register_anti_halting_producer,
        };

        let directory = tempfile::tempdir().expect("queue dir");
        let store = NotificationStore::open_at_url(&format!(
            "sqlite:{}",
            directory.path().join("queue.sqlite").display()
        ))
        .await
        .expect("open the session queue");
        let mut allowlist = AdmissionAllowlist::new();
        register_anti_halting_producer(&mut allowlist);
        let queue = AgentEventQueue::new(store.pool().clone(), allowlist);
        let channel = AntiHaltingChannel::new(
            AgentSessionProgress::new(queue.clone(), "recorder:hmsg5"),
            org,
            session,
            session,
        );
        let engine = Arc::new(HangDiagnosticEngine::new(
            Arc::new(ah_hang_diag::engine::mock::MockBackend::new()),
            EngineConfig::default(),
        ));
        let evidence = tempfile::tempdir().expect("evidence dir");
        // The hang ladder stays out of it (no command reaches its deadline),
        // and so does the loop detector (no command is repeated three
        // times): only the thinking-stall detector can publish.
        let mut config = AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_secs(3_600))
            .with_evidence_dir(evidence.path())
            .with_stall_timeout(THINKING_STALL_STALL);
        config.behaviour.stall_warning_timeout = THINKING_STALL_WARNING;
        let setup = LiveAntiHaltingSetup::new(config, session)
            .with_channel(channel)
            .with_engine(engine);
        (
            LiveCommands::new(setup, Arc::new(AtomicUsize::new(0))),
            queue,
            [directory, evidence],
        )
    }

    /// Hand `entries` — what a session watcher emitted for one step of the
    /// agent's — to the live session the way the recorder does
    /// (`ah-tui/src/record.rs`): through `AgentActivityReader`, every
    /// activity it makes of them, then one sampling tick.
    fn thinking_stall_step(
        live: &mut LiveCommands,
        reader: &mut AgentActivityReader,
        entries: &[crate::session_watchers::SessionEntryType],
    ) {
        for entry in entries {
            for activity in reader.observe(entry) {
                live.agent_activity(activity);
            }
        }
        live.check();
    }

    /// A session that runs a command every minute and writes no file is not
    /// a thinking stall (`issues/2026-11-27-thinking-stall-fires-while-the-
    /// agent-runs-a-command-every-minute.org`, milestone HMSG5;
    /// specs/Agent-Notification-Channel.md § "The two behavioural detectors
    /// (M12)", and `specs/Agent-Anti-Halting.md` § "How it is wired, and what
    /// "meaningful progress" means here": a new command run is progress).
    ///
    /// The observed session was Claude Code 2.1.322 on macOS diagnosing an
    /// unreachable host: for ten minutes it ran a Bash command about once a
    /// minute — ssh attempts, a probe of the remote sshd, a terminal's
    /// screen read — most of them failing or printing little, none writing
    /// a file. Its commands never reached the command-trace shim: Claude
    /// Code's macOS binary is signed with the hardened runtime and no
    /// `com.apple.security.cs.allow-dyld-environment-variables`, so dyld
    /// drops `DYLD_INSERT_LIBRARIES` and the shim never loads into it. What
    /// the detectors saw was only the session file, and they took each Bash
    /// call for a model turn without a change: `analysis_paralysis`.
    ///
    /// So the commands here reach the session the only way they did there:
    /// as Claude Code `Bash` tool calls in its native session file (the
    /// `ToolUse`/`ToolResult` pair `session_watchers/claude_code.rs` makes
    /// of a `tool_use` block and its `tool_result`), with no report from the
    /// shim, most results errors. The session runs them for more than twice
    /// the stall timeout; nothing may be published.
    ///
    /// @tag anti-halting
    /// @tag agent-notification-channel
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_session_that_runs_a_command_every_minute_is_not_a_thinking_stall() {
        use crate::session_watchers::SessionEntryType;
        use ah_notification_routing::THINKING_STALL;

        const ORG: &str = "org-hmsg5";
        const SESSION: &str = "ses_hmsg5_commands";
        /// The observed session's commands, in kind: ssh attempts (one of
        /// them run twice in a row, as a retry is), a probe of the remote
        /// sshd, a terminal's screen read, a look at the ssh configuration.
        const COMMANDS: [&str; 6] = [
            "ssh -o ConnectTimeout=10 m4 'echo hello'",
            "ssh -o ConnectTimeout=10 m4 'echo hello'",
            "ssh -v -o ConnectTimeout=10 m4 'echo hello' 2>&1 | tail -30",
            "ping -c 3 10.0.0.44 2>&1 | tail -3",
            "nc -z -w 5 10.0.0.44 22; echo \"exit=$?\"",
            "tmux capture-pane -p -t main:1 | tail -20",
        ];

        let (mut live, queue, _directories) = thinking_stall_session(ORG, SESSION).await;
        let mut reader = AgentActivityReader::default();
        for step in 0..THINKING_STALL_STEPS {
            let id = format!("toolu_{step:02}");
            let command = COMMANDS[step % COMMANDS.len()];
            thinking_stall_step(
                &mut live,
                &mut reader,
                &[
                    SessionEntryType::ToolUse {
                        tool_name: "Bash".to_string(),
                        tool_id: Some(id.clone()),
                        args: serde_json::json!({
                            "command": command,
                            "description": "Probe the unreachable host",
                        }),
                    },
                    SessionEntryType::ToolResult {
                        tool_id: id,
                        content: "ssh: connect to host m4 port 22: Operation timed out".to_string(),
                        // Most of them failed.
                        is_error: step % 4 != 0,
                    },
                ],
            );
            tokio::time::sleep(THINKING_STALL_STEP).await;
        }
        let events = settled_events(&queue, ORG, SESSION).await;
        let stalls: Vec<_> =
            events.iter().filter(|event| event.kind.as_str() == THINKING_STALL).collect();
        assert!(
            stalls.is_empty(),
            "a session that ran a command every {THINKING_STALL_STEP:?} for \
             {:?} (stall timeout {THINKING_STALL_STALL:?}) was told it made no progress: \
             {stalls:#?}",
            THINKING_STALL_STEP * THINKING_STALL_STEPS as u32
        );
        live.finish().await;
    }

    /// The other half of the same contract: a session whose tool calls run
    /// nothing — no command, no file written, no output — for the same time
    /// still gets its `thinking.stall`, classified as the observed one was.
    /// It keeps the pace of
    /// [`test_a_session_that_runs_a_command_every_minute_is_not_a_thinking_stall`]
    /// and differs from it only in the tool it calls: `Glob` runs no
    /// command and reads no file.
    ///
    /// @tag anti-halting
    /// @tag agent-notification-channel
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_session_that_runs_nothing_still_gets_a_thinking_stall() {
        use crate::session_watchers::SessionEntryType;
        use ah_notification_routing::THINKING_STALL;

        const ORG: &str = "org-hmsg5";
        const SESSION: &str = "ses_hmsg5_nothing";

        let (mut live, queue, _directories) = thinking_stall_session(ORG, SESSION).await;
        let mut reader = AgentActivityReader::default();
        for step in 0..THINKING_STALL_STEPS {
            let id = format!("toolu_{step:02}");
            thinking_stall_step(
                &mut live,
                &mut reader,
                &[
                    SessionEntryType::ToolUse {
                        tool_name: "Glob".to_string(),
                        tool_id: Some(id.clone()),
                        args: serde_json::json!({ "pattern": format!("**/*{step}*.rs") }),
                    },
                    SessionEntryType::ToolResult {
                        tool_id: id,
                        content: "No files found".to_string(),
                        is_error: false,
                    },
                ],
            );
            tokio::time::sleep(THINKING_STALL_STEP).await;
        }
        let events = eventually_events(&queue, ORG, SESSION, |events| {
            events.iter().any(|event| event.kind.as_str() == THINKING_STALL)
        })
        .await;
        let stalls: Vec<_> =
            events.iter().filter(|event| event.kind.as_str() == THINKING_STALL).collect();
        assert_eq!(
            stalls.len(),
            1,
            "a session that runs nothing is told so, once: {events:#?}"
        );
        assert!(
            stalls[0].summary.contains("analysis_paralysis"),
            "model turns without a change: {:#?}",
            stalls[0]
        );
        live.finish().await;
    }

    /// Running the **same** command again is not progress, whichever source
    /// saw it (`specs/Agent-Anti-Halting.md` § "How it is wired, and what
    /// "meaningful progress" means here"): a session whose command tool
    /// calls rerun one command, at the pace of
    /// [`test_a_session_that_runs_a_command_every_minute_is_not_a_thinking_stall`],
    /// still gets its `thinking.stall`. This pins the per-source repeat check
    /// in `LiveCommands` (`last_command_call`), which the monitor's count
    /// (`AntiHaltingMonitor::update_workspace_progress`) relies on its caller
    /// to make.
    ///
    /// @tag anti-halting
    /// @tag agent-notification-channel
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_session_that_reruns_one_command_still_gets_a_thinking_stall() {
        use crate::session_watchers::SessionEntryType;
        use ah_notification_routing::THINKING_STALL;

        const ORG: &str = "org-hmsg5";
        const SESSION: &str = "ses_hmsg5_rerun";

        let (mut live, queue, _directories) = thinking_stall_session(ORG, SESSION).await;
        let mut reader = AgentActivityReader::default();
        for step in 0..THINKING_STALL_STEPS {
            let id = format!("toolu_{step:02}");
            thinking_stall_step(
                &mut live,
                &mut reader,
                &[
                    SessionEntryType::ToolUse {
                        tool_name: "Bash".to_string(),
                        tool_id: Some(id.clone()),
                        args: serde_json::json!({
                            "command": "ssh -o ConnectTimeout=10 m4 'echo hello'",
                        }),
                    },
                    SessionEntryType::ToolResult {
                        tool_id: id,
                        content: "ssh: connect to host m4 port 22: Operation timed out".to_string(),
                        is_error: true,
                    },
                ],
            );
            tokio::time::sleep(THINKING_STALL_STEP).await;
        }
        let events = eventually_events(&queue, ORG, SESSION, |events| {
            events.iter().any(|event| event.kind.as_str() == THINKING_STALL)
        })
        .await;
        let stalls: Vec<_> =
            events.iter().filter(|event| event.kind.as_str() == THINKING_STALL).collect();
        assert_eq!(
            stalls.len(),
            1,
            "a session that reruns one command is told it made no progress, once: {events:#?}"
        );
        live.finish().await;
    }

    /// Read the session's queue once the class-1 producer has had time to
    /// act on everything it was handed: for asserting that **nothing more**
    /// was published, where waiting for a condition would wait for the whole
    /// timeout every time.
    async fn settled_events(
        queue: &ah_notification_routing::AgentEventQueue,
        org: &str,
        session: &str,
    ) -> Vec<ah_notification_routing::NotificationEvent> {
        tokio::time::sleep(Duration::from_millis(300)).await;
        queue
            .read_from(org, session, ah_notification_routing::NO_EVENT_SEEN)
            .await
            .expect("read the queue")
    }

    /// Read the session's queue until what it hands a reader satisfies
    /// `done` (the class-1 producer runs on its own task), at most 10 s.
    async fn eventually_events(
        queue: &ah_notification_routing::AgentEventQueue,
        org: &str,
        session: &str,
        done: impl Fn(&[ah_notification_routing::NotificationEvent]) -> bool,
    ) -> Vec<ah_notification_routing::NotificationEvent> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let events = queue
                .read_from(org, session, ah_notification_routing::NO_EVENT_SEEN)
                .await
                .expect("read the queue");
            if done(&events) || Instant::now() >= deadline {
                return events;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// A [`CommandTakeover`] test double that reports a pre-detached real
    /// process tree (rooted at `root_pid`), or a failure, so the live in-band
    /// path can be driven both ways with real processes.
    #[cfg(unix)]
    struct StubTakeover {
        root_pid: Option<u32>,
        /// Release the agent's call **without** reserving ownership first — a
        /// transport in breach of [`TakeoverRequest::reserve`]'s contract.
        skip_reservation: bool,
        /// Every request the monitor made: the pid and the rendered block.
        requests: std::sync::Mutex<Vec<(u32, String)>>,
    }

    #[cfg(unix)]
    impl StubTakeover {
        fn new(root_pid: Option<u32>) -> Arc<Self> {
            Arc::new(Self {
                root_pid,
                skip_reservation: false,
                requests: std::sync::Mutex::new(Vec::new()),
            })
        }

        /// A transport that commits without reserving ownership.
        fn without_reservation(root_pid: u32) -> Arc<Self> {
            Arc::new(Self {
                root_pid: Some(root_pid),
                skip_reservation: true,
                requests: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn requests(&self) -> Vec<(u32, String)> {
            self.requests.lock().map(|requests| requests.clone()).unwrap_or_default()
        }
    }

    #[cfg(unix)]
    impl CommandTakeover for StubTakeover {
        fn take_over(&self, request: TakeoverRequest<'_>) -> Result<(), TakeoverUnavailable> {
            if let Ok(mut requests) = self.requests.lock() {
                requests.push((request.pid, request.block.render()));
            }
            let Some(root_pid) = self.root_pid else {
                return Err(TakeoverUnavailable("stub: no terminal available".into()));
            };
            if !self.skip_reservation {
                // The contract: reserve before the agent is told anything.
                let start = ah_background_proc::host_process(root_pid)
                    .map(|process| process.start)
                    .ok_or_else(|| TakeoverUnavailable("stub: the root is not running".into()))?;
                (request.reserve)(root_pid, start, None).map_err(TakeoverUnavailable)?;
            }
            Ok(())
        }
    }

    /// Whether `pid` has terminated (gone, or an unreaped zombie).
    ///
    /// Read from the process table directly, never through a `ps` subprocess:
    /// a `ps` that cannot be run is no evidence of death, and on NixOS there
    /// is no `/bin/ps` to run (`ah_test_process_tree::state`).
    #[cfg(unix)]
    fn pid_terminated(pid: u32) -> bool {
        ah_test_process_tree::pid_terminated(pid)
    }

    /// Build a one-command live monitor (MockBackend, real queue, `ManualClock`)
    /// whose single command resolves to `auto_background` (in-band), optionally
    /// with `takeover` installed. Returns the monitor, the queue to read, and
    /// the command's pid.
    #[cfg(unix)]
    async fn in_band_monitor(
        pid: u32,
        takeover: Option<Arc<dyn CommandTakeover>>,
        interactive: InteractiveBackgroundSettings,
        store: &ah_notification_routing::NotificationStore,
    ) -> (LiveCommands, ah_notification_routing::AgentEventQueue) {
        monitor_with_mode(
            pid,
            takeover,
            interactive,
            store,
            ah_command_trace_server::anti_halting::ProcessTimeoutMode::AutoBackground,
        )
        .await
    }

    /// [`in_band_monitor`] with `[anti_halting.process_timeouts] mode` set to
    /// `mode`, so the same command can be driven through either delivery.
    #[cfg(unix)]
    async fn monitor_with_mode(
        pid: u32,
        takeover: Option<Arc<dyn CommandTakeover>>,
        interactive: InteractiveBackgroundSettings,
        store: &ah_notification_routing::NotificationStore,
        mode: ah_command_trace_server::anti_halting::ProcessTimeoutMode,
    ) -> (LiveCommands, ah_notification_routing::AgentEventQueue) {
        monitor_recording_to(pid, takeover, interactive, store, mode, None).await
    }

    /// [`monitor_with_mode`] whose session events go to `session_events`, as
    /// the recorder hands its sender in
    /// ([`LiveAntiHaltingSetup::with_session_events`]).
    #[cfg(unix)]
    async fn monitor_recording_to(
        pid: u32,
        takeover: Option<Arc<dyn CommandTakeover>>,
        interactive: InteractiveBackgroundSettings,
        store: &ah_notification_routing::NotificationStore,
        mode: ah_command_trace_server::anti_halting::ProcessTimeoutMode,
        session_events: Option<mpsc::UnboundedSender<RecordedSessionEvent>>,
    ) -> (LiveCommands, ah_notification_routing::AgentEventQueue) {
        use ah_command_trace_server::anti_halting::{ManualClock, ProcessTimeoutSettings};
        use ah_hang_diag::engine::LevelFindings;
        use ah_hang_diag::{BlockedCategory, Classification, DiagnosticLevel, EngineConfig};
        use ah_notification_routing::{
            AdmissionAllowlist, AgentEventQueue, AgentSessionProgress, AntiHaltingChannel,
            register_anti_halting_producer, register_command_returned_producer,
        };

        const ORG: &str = "org-m11p2";
        const SESSION: &str = "ses_m11p2_inband";
        let mut allowlist = AdmissionAllowlist::new();
        register_anti_halting_producer(&mut allowlist);
        // What the recorder's own allowlist arms beside it (ICH1 D5).
        register_command_returned_producer(&mut allowlist);
        let queue = AgentEventQueue::new(store.pool().clone(), allowlist);
        let channel = AntiHaltingChannel::new(
            AgentSessionProgress::new(queue.clone(), "recorder:m11p2"),
            ORG,
            SESSION,
            SESSION,
        );
        let backend = ah_hang_diag::engine::mock::MockBackend::new()
            .with_process(pid, std::process::id(), "sh")
            .with_level(
                pid,
                DiagnosticLevel::L1,
                LevelFindings::classified(Classification::new(BlockedCategory::Interactive, 0.95)),
                Duration::ZERO,
            );
        let engine = Arc::new(HangDiagnosticEngine::new(
            Arc::new(backend),
            EngineConfig::default(),
        ));
        let evidence = tempfile::tempdir().expect("evidence dir");
        let config = AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(5))
            .with_progress_aware(false)
            .with_max_timeout_extensions(0)
            .with_evidence_dir(evidence.path())
            .with_process_timeouts(
                ProcessTimeoutSettings {
                    mode,
                    ..ProcessTimeoutSettings::default()
                }
                .validated()
                .0,
            )
            .with_interactive_background(interactive);
        let mut setup = LiveAntiHaltingSetup::new(config, SESSION)
            .with_channel(channel)
            .with_engine(engine)
            .with_clock(Arc::new(ManualClock::new()));
        if let Some(takeover) = takeover {
            setup = setup.with_takeover(takeover);
        }
        if let Some(events) = session_events {
            setup = setup.with_session_events(events);
        }
        // Keep the evidence dir alive for the monitor's lifetime.
        std::mem::forget(evidence);
        let live = LiveCommands::new(setup, Arc::new(AtomicUsize::new(0)));
        (live, queue)
    }

    /// Per-test log file, named (with its size) in assertion messages, with
    /// the relays' own diagnostics beside it.
    #[cfg(unix)]
    struct TakeoverLog {
        path: PathBuf,
        file: std::fs::File,
    }

    #[cfg(unix)]
    impl TakeoverLog {
        fn new(test: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-agents-takeover-test-logs");
            let _ = std::fs::create_dir_all(&dir);
            let nanos = SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos());
            let path = dir.join(format!("{test}-{}-{nanos}.log", std::process::id()));
            let file = std::fs::File::create(&path).expect("create the test log");
            Self { path, file }
        }

        fn line(&mut self, message: impl AsRef<str>) {
            use std::io::Write as _;
            let _ = writeln!(self.file, "{}", message.as_ref());
        }

        /// Where the relays of this test log (`AH_COMMAND_RELAY_LOG`).
        fn relay_log(&self) -> PathBuf {
            self.path.with_extension("relay.log")
        }
    }

    #[cfg(unix)]
    impl std::fmt::Display for TakeoverLog {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let size = std::fs::metadata(&self.path).map(|file| file.len()).unwrap_or(0);
            let relays = std::fs::read_to_string(self.relay_log()).unwrap_or_default();
            write!(
                f,
                "log={} ({size} bytes)\n--- relay log ---\n{relays}",
                self.path.display()
            )
        }
    }

    /// The `ah-command-relay` binary the takeover transport runs. Built by
    /// `just build-rust-test-binaries` with the rest of the helper binaries;
    /// a test must fail rather than skip without it.
    #[cfg(unix)]
    fn relay_binary() -> PathBuf {
        let binary = crate::command_trace_bridge::relay_takeover::find_relay_binary()
            .unwrap_or_else(|| {
                panic!(
                    "the ah-command-relay binary is not beside {:?}; build it (cargo build -p \
                     ah-command-relay, or `just test-rust-package ah-agents`, which pre-builds \
                     the helper binaries)",
                    std::env::current_exe().ok()
                )
            });
        // A stale binary would make every test below exercise the previous
        // build — and pass against a mutation of the current source.
        let sources = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .map(|crates| crates.join("ah-command-relay/src"))
            .unwrap_or_default();
        ah_command_relay::testing::require_fresh(
            &binary,
            &sources,
            "cargo build -p ah-command-relay",
        );
        binary
    }

    /// Spawn `script` under the transport's relay the way every surveyed
    /// harness spawns a command: in a session of its own, on pipes — standard
    /// input among them, so a command that reads it blocks instead of seeing
    /// end-of-file (`specs/Agent-Anti-Halting.md` § "What each harness waits
    /// for"). The caller holds the standard input it returns open.
    #[cfg(unix)]
    fn spawn_relayed(
        tree: &mut ah_test_process_tree::ProcessTree,
        transport: &crate::command_trace_bridge::relay_takeover::RelayTakeover,
        script: &str,
    ) -> std::process::Child {
        use std::os::unix::process::CommandExt as _;

        let environment = transport.agent_environment();
        let mut command = std::process::Command::new(
            environment
                .iter()
                .find(|(key, _): &&(String, String)| {
                    key == ah_command_trace_proto::command_relay::RELAY_PATH_ENV
                })
                .map(|(_, value)| value.clone())
                .expect("the relay binary"),
        );
        command
            .args(["--exec", "/bin/sh", "--", "sh", "-c", script])
            .envs(environment)
            .env_remove("AI_AGENT")
            .env(tree.marker(), "relay_transport")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        // SAFETY: `setsid` in the forked child before exec is async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().expect("spawn the relay");
        tree.adopt(child.id());
        child
    }

    /// As [`spawn_relayed`], but the relay runs on a **pseudo-terminal** —
    /// the shape an agent that gives its commands a terminal produces, whose
    /// takeover hands the manager a terminal rather than pipes. Returns the
    /// agent's side of that terminal with the child.
    #[cfg(unix)]
    // `TIOCSCTTY` is a `u32` on macOS and a `c_ulong` on Linux, while `ioctl`
    // takes a `c_ulong` on both: the cast is needed on one and redundant on
    // the other.
    #[allow(clippy::unnecessary_cast)]
    fn spawn_relayed_on_a_terminal(
        tree: &mut ah_test_process_tree::ProcessTree,
        transport: &crate::command_trace_bridge::relay_takeover::RelayTakeover,
        log: &TakeoverLog,
        script: &str,
    ) -> (std::process::Child, std::fs::File) {
        use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
        use std::os::unix::process::CommandExt as _;

        let mut master_fd: libc::c_int = -1;
        let mut slave_fd: libc::c_int = -1;
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        size.ws_col = 80;
        size.ws_row = 24;
        // SAFETY: openpty(3) with two out-parameters and a window size; the
        // name and termios arguments are optional and left null.
        //
        // `unnecessary_mut_passed` is allowed because the `&mut` on the size is
        // what makes this portable: macOS declares that argument
        // `*mut winsize` and Linux `*const`, and only a `&mut` coerces to
        // both. Clippy only ever sees one of the two signatures, so on Linux it
        // reads the reference as needlessly mutable. `-D warnings` turns that
        // into a build failure for the whole crate's test target.
        #[allow(clippy::unnecessary_mut_passed)]
        let opened = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                // A raw `*mut`: macOS declares the size `*mut`, Linux `*const`,
                // and a `*mut` coerces to either. A `&mut` reference compiled on
                // both but trips Linux clippy's `unnecessary_mut_passed`.
                &raw mut size,
            )
        };
        assert_eq!(opened, 0, "openpty: {}", std::io::Error::last_os_error());
        // SAFETY: both descriptors are fresh and owned by this process.
        let master = unsafe { std::fs::File::from_raw_fd(master_fd) };
        let slave = unsafe { OwnedFd::from_raw_fd(slave_fd) };
        // `openpty` returns inheritable descriptors. The relay refuses to
        // interpose on a command that would keep another copy of a relayed
        // standard stream, and the agent's own side must not survive in the
        // command either, so neither original crosses the exec: the master is
        // closed on exec, and the slave is closed here before the spawn (the
        // child gets the three clones below as its standard streams).
        // SAFETY: fcntl(2) on a live owned descriptor.
        assert_eq!(
            unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) },
            0,
            "close the agent's terminal on exec: {}",
            std::io::Error::last_os_error()
        );

        let environment = transport.agent_environment();
        let mut command = std::process::Command::new(
            environment
                .iter()
                .find(|(key, _): &&(String, String)| {
                    key == ah_command_trace_proto::command_relay::RELAY_PATH_ENV
                })
                .map(|(_, value)| value.clone())
                .expect("the relay binary"),
        );
        command
            .args(["--exec", "/bin/sh", "--", "sh", "-c", script])
            .envs(environment)
            .env_remove("AI_AGENT")
            .env(tree.marker(), "relay_transport_terminal")
            .env(ah_command_relay::log::LOG_ENV, log.relay_log())
            .stdin(slave.try_clone().expect("the terminal for the relay's input"))
            .stdout(slave.try_clone().expect("the terminal for the relay's output"))
            .stderr(slave.try_clone().expect("the terminal for the relay's error"));
        // The relay only relays a terminal that is the command's OWN: its
        // controlling terminal, in a session it leads (`check_terminals` in
        // `ah-command-relay`). That is what an agent running a command on a
        // pseudo-terminal sets up, and what this reproduces: a new session,
        // then the slave (already standard input here — the standard library
        // redirects the child's descriptors before it runs these callbacks)
        // made its controlling terminal.
        //
        // SAFETY: `setsid` and `ioctl` in the forked child before exec are
        // async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as libc::c_ulong, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        drop(slave);
        let child = command.spawn().expect("spawn the relay on a terminal");
        tree.adopt(child.id());
        (child, master)
    }

    /// The pid of the command the transport's relay started, once it has
    /// registered.
    #[cfg(unix)]
    fn awaited_command(
        transport: &crate::command_trace_bridge::relay_takeover::RelayTakeover,
        log: &mut TakeoverLog,
    ) -> u32 {
        awaited_command_after(transport, &[], log)
    }

    /// The pid of the **next** command to register, ignoring those already
    /// known — a test that relays more than one command must not pick an
    /// earlier one up again.
    #[cfg(unix)]
    fn awaited_command_after(
        transport: &crate::command_trace_bridge::relay_takeover::RelayTakeover,
        known: &[u32],
        log: &mut TakeoverLog,
    ) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(pid) =
                transport.relayed_commands().into_iter().find(|pid| !known.contains(pid))
            {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the relay registered its command: {log}");
    }

    /// Wait for the process the agent waits on to end, at most `timeout`: a
    /// takeover that never happens must **fail** the test promptly, not hang
    /// it until the process tree's teardown.
    #[cfg(unix)]
    async fn released_within(
        child: &mut std::process::Child,
        timeout: Duration,
        log: &TakeoverLog,
    ) -> std::process::ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status,
                Ok(None) => {}
                Err(error) => panic!("waiting for the agent's child: {error}: {log}"),
            }
            assert!(
                Instant::now() < deadline,
                "the agent's call must be released within {timeout:?} of the conclusion: {log}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Poll `done` until it holds, for up to `timeout`.
    #[cfg(unix)]
    async fn eventually(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if done() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Drive `live` until its single command is concluded.
    #[cfg(unix)]
    fn conclude(live: &mut LiveCommands) {
        let deadline = Instant::now() + Duration::from_secs(10);
        std::thread::sleep(Duration::from_millis(20));
        while live.commands.values().any(|command| command.monitor.concluded().is_none()) {
            assert!(Instant::now() < deadline, "the command is concluded");
            live.check();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Poll until `pid` has terminated, for up to five seconds.
    #[cfg(unix)]
    async fn eventually_terminated(pid: u32) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if pid_terminated(pid) || Instant::now() >= deadline {
                return pid_terminated(pid);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Open a fresh queue database in `directory`.
    #[cfg(unix)]
    async fn queue_store(directory: &Path) -> ah_notification_routing::NotificationStore {
        ah_notification_routing::NotificationStore::open_at_url(&format!(
            "sqlite:{}",
            directory.join("queue.sqlite").display()
        ))
        .await
        .expect("open the queue")
    }

    /// Deliverable 2: with a takeover transport, an `auto_background`
    /// conclusion is delivered in-band — the transport is handed the command's
    /// `[AH-ANTI-HALT]` block (synthetic exit code 119), the tree is adopted
    /// into the background manager under the command's description and **not**
    /// published on the queue — and session end terminates the taken-over tree.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_in_band_takeover_adopts_the_tree_and_session_end_reaps_it() {
        use ah_notification_routing::STALL_CONCLUDED;
        use ah_test_process_tree::ProcessTree;

        let mut tree = ProcessTree::new("live_inband_takeover");
        let child = tree
            .spawn(std::process::Command::new("/bin/sh").args(["-c", "sleep 100000"]))
            .expect("spawn a real stand-in command");
        let pid = child.id();

        let directory = tempfile::tempdir().expect("queue dir");
        let store = queue_store(directory.path()).await;

        let stub = StubTakeover::new(Some(pid));
        let (mut live, queue) = in_band_monitor(
            pid,
            Some(stub.clone()),
            InteractiveBackgroundSettings::default(),
            &store,
        )
        .await;
        live.started(
            u64::from(pid),
            pid,
            std::process::id(),
            "/bin/sh",
            &args(&["/bin/sh", "-c", "sleep 100000"]),
            StartMarks::default(),
        );
        conclude(&mut live);

        let requests = stub.requests();
        assert_eq!(requests.len(), 1, "one takeover request: {requests:?}");
        let (requested_pid, block) = &requests[0];
        assert_eq!(*requested_pid, pid);
        assert!(block.starts_with("[AH-ANTI-HALT]"), "{block}");
        assert!(
            block.contains("COMMAND: /bin/sh -c 'sleep 100000'\n"),
            "{block}"
        );
        assert!(block.contains("CLASSIFICATION: interactive"), "{block}");
        assert!(
            block.contains(
                "Exit code: 119 (detached - still running, not a failure; do not re-run)"
            ),
            "{block}"
        );
        assert_eq!(live.background.taken_over_count(), 1, "the tree is adopted");
        assert_eq!(
            live.background
                .list()
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["/bin/sh -c 'sleep 100000'"],
            "the managed entry is named by its command"
        );
        let events = queue
            .read_from(
                "org-m11p2",
                "ses_m11p2_inband",
                ah_notification_routing::NO_EVENT_SEEN,
            )
            .await
            .expect("read the queue");
        assert!(
            !events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED),
            "an in-band conclusion is not published on the queue: {events:#?}"
        );

        // Session end terminates the taken-over tree.
        assert!(!pid_terminated(pid), "the taken-over tree keeps running");
        live.finish().await;
        assert!(
            eventually_terminated(pid).await,
            "session end must terminate the taken-over tree (pid {pid})"
        );
    }

    /// The monitor's tick is the auto-termination watchdog: a taken-over tree
    /// left without interaction for `[anti_halting.interactive_background]
    /// timeout` is terminated while the session is still running.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_taken_over_tree_is_auto_terminated_by_the_monitors_tick() {
        use ah_test_process_tree::ProcessTree;

        let mut tree = ProcessTree::new("live_inband_watchdog");
        let child = tree
            .spawn(std::process::Command::new("/bin/sh").args(["-c", "sleep 100000"]))
            .expect("spawn a real stand-in command");
        let pid = child.id();
        let directory = tempfile::tempdir().expect("queue dir");
        let store = queue_store(directory.path()).await;

        let interactive = InteractiveBackgroundSettings {
            timeout: Duration::from_millis(200),
            ..InteractiveBackgroundSettings::default()
        };
        let (mut live, _queue) =
            in_band_monitor(pid, Some(StubTakeover::new(Some(pid))), interactive, &store).await;
        live.started(
            u64::from(pid),
            pid,
            std::process::id(),
            "/bin/sh",
            &args(&["/bin/sh", "-c", "sleep 100000"]),
            StartMarks::default(),
        );
        conclude(&mut live);
        assert_eq!(live.background.taken_over_count(), 1, "the tree is adopted");
        live.check();
        assert_eq!(
            live.background.taken_over_count(),
            1,
            "a tick before the timeout leaves it running"
        );
        assert!(!pid_terminated(pid), "still running before its timeout");

        tokio::time::sleep(Duration::from_millis(300)).await;
        live.check();
        assert_eq!(
            live.background.taken_over_count(),
            0,
            "the expired tree is no longer managed"
        );
        assert!(
            eventually_terminated(pid).await,
            "the monitor's tick must terminate the expired taken-over tree (pid {pid})"
        );
        live.finish().await;
    }

    /// The transport is never asked to detach a command the background
    /// manager would then refuse (`[anti_halting.interactive_background]
    /// enabled = false`, or at `max_concurrent`): the agent is never told a
    /// command ended that nobody would own. The conclusion degrades to the
    /// queue and the command is left alone.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_in_band_takeover_is_not_attempted_when_the_manager_would_refuse() {
        use ah_notification_routing::STALL_CONCLUDED;

        for (label, interactive) in [
            (
                "disabled",
                InteractiveBackgroundSettings {
                    enabled: false,
                    ..InteractiveBackgroundSettings::default()
                },
            ),
            (
                "max_concurrent = 0",
                InteractiveBackgroundSettings {
                    max_concurrent: 0,
                    ..InteractiveBackgroundSettings::default()
                },
            ),
        ] {
            let pid = std::process::id();
            let directory = tempfile::tempdir().expect("queue dir");
            let store = queue_store(directory.path()).await;
            let stub = StubTakeover::new(Some(pid));
            let (mut live, queue) =
                in_band_monitor(pid, Some(stub.clone()), interactive, &store).await;
            live.started(
                u64::from(pid),
                pid,
                std::process::id(),
                "/bin/sh",
                &args(&["/bin/sh", "-c", "read x"]),
                StartMarks::default(),
            );
            conclude(&mut live);

            assert!(
                stub.requests().is_empty(),
                "{label}: the transport must not be asked to detach anything"
            );
            assert_eq!(live.background.taken_over_count(), 0, "{label}");
            let events = eventually_events(&queue, "org-m11p2", "ses_m11p2_inband", |events| {
                events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED)
            })
            .await;
            assert!(
                events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED),
                "{label}: the conclusion degrades to the queue: {events:#?}"
            );
            live.finish().await;
        }
    }

    /// Deliverable 2 (safe degradation): with no takeover transport (a session
    /// the recorder installed none for) an `auto_background` conclusion is
    /// published on the queue instead, so the agent's call never hangs.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_in_band_without_a_transport_degrades_to_the_queue() {
        use ah_notification_routing::STALL_CONCLUDED;

        let pid = std::process::id(); // a live pid the monitor can inspect
        let directory = tempfile::tempdir().expect("queue dir");
        let store = queue_store(directory.path()).await;

        let (mut live, queue) =
            in_band_monitor(pid, None, InteractiveBackgroundSettings::default(), &store).await;
        live.started(
            u64::from(pid),
            pid,
            std::process::id(),
            "/bin/sh",
            &args(&["/bin/sh", "-c", "read x"]),
            StartMarks::default(),
        );
        conclude(&mut live);

        assert_eq!(
            live.background.taken_over_count(),
            0,
            "nothing is taken over without a transport"
        );
        let events = eventually_events(&queue, "org-m11p2", "ses_m11p2_inband", |events| {
            events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED)
        })
        .await;
        assert!(
            events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED
                && event.summary.contains(&format!("pid {pid}"))),
            "the conclusion degrades to the queue: {events:#?}"
        );
        live.finish().await;
    }

    /// The live monitor of an in-place session persists a concluded stall's
    /// bundle in the session's working tree — `.ah/diagnostics` anchored at
    /// `--repo`, as `ah agent record` resolves it — and the queued
    /// `stall.concluded` names that bundle, yet the working copy's
    /// `git status` stays clean: the evidence is never committed.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_live_conclusion_leaves_the_working_copys_status_clean() {
        use ah_command_trace_server::anti_halting::{
            DEFAULT_EVIDENCE_DIR, ManualClock, ProcessTimeoutMode, ProcessTimeoutSettings,
        };
        use ah_hang_diag::engine::LevelFindings;
        use ah_hang_diag::{BlockedCategory, Classification, DiagnosticLevel, EngineConfig};
        use ah_notification_routing::{
            AdmissionAllowlist, AgentEventQueue, AgentSessionProgress, AntiHaltingChannel,
            STALL_CONCLUDED, register_anti_halting_producer,
        };

        const ORG: &str = "org-evidence";
        const SESSION: &str = "ses_evidence_in_place";
        let mut log = TakeoverLog::new("live_conclusion_status_clean");
        let git = |log: &mut TakeoverLog, dir: &Path, args: &[&str]| -> String {
            let output = std::process::Command::new("git")
                .args(["-c", "core.hooksPath=/dev/null"])
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .reliable_output()
                .expect("run git");
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            log.line(format!(
                "$ git {}\n{stdout}{}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr)
            ));
            assert!(output.status.success(), "git {args:?} failed: {log}");
            stdout
        };

        // The session's working copy: a repository with its own tracked
        // `.ah/config.toml`, clean before the session runs.
        let repo = tempfile::tempdir().expect("working copy");
        std::fs::create_dir_all(repo.path().join(".ah")).expect("create .ah");
        std::fs::write(repo.path().join(".ah/config.toml"), "[anti_halting]\n")
            .expect("write the repository's configuration");
        git(&mut log, repo.path(), &["init", "-q", "-b", "main"]);
        git(&mut log, repo.path(), &["add", "-A"]);
        git(&mut log, repo.path(), &["commit", "-q", "-m", "init"]);
        assert_eq!(
            git(
                &mut log,
                repo.path(),
                &["status", "--porcelain", "--untracked-files=all"]
            ),
            "",
            "clean before the session: {log}"
        );

        let directory = tempfile::tempdir().expect("queue dir");
        let store = queue_store(directory.path()).await;
        let mut allowlist = AdmissionAllowlist::new();
        register_anti_halting_producer(&mut allowlist);
        let queue = AgentEventQueue::new(store.pool().clone(), allowlist);
        let channel = AntiHaltingChannel::new(
            AgentSessionProgress::new(queue.clone(), "recorder:evidence"),
            ORG,
            SESSION,
            SESSION,
        );
        let pid = std::process::id(); // a live pid the monitor can inspect
        let backend = ah_hang_diag::engine::mock::MockBackend::new()
            .with_process(pid, std::process::id(), "sh")
            .with_level(
                pid,
                DiagnosticLevel::L1,
                LevelFindings::classified(Classification::new(BlockedCategory::Interactive, 0.95)),
                Duration::ZERO,
            );
        let engine = Arc::new(HangDiagnosticEngine::new(
            Arc::new(backend),
            EngineConfig::default(),
        ));
        let config = AntiHaltingConfig::default()
            .with_initial_timeout(Duration::from_millis(5))
            .with_progress_aware(false)
            .with_max_timeout_extensions(0)
            .with_evidence_dir(repo.path().join(DEFAULT_EVIDENCE_DIR))
            .with_process_timeouts(
                ProcessTimeoutSettings {
                    mode: ProcessTimeoutMode::Monitor,
                    ..ProcessTimeoutSettings::default()
                }
                .validated()
                .0,
            );
        let setup = LiveAntiHaltingSetup::new(config, SESSION)
            .with_channel(channel)
            .with_engine(engine)
            .with_clock(Arc::new(ManualClock::new()));
        let mut live = LiveCommands::new(setup, Arc::new(AtomicUsize::new(0)));
        live.started(
            u64::from(pid),
            pid,
            std::process::id(),
            "/bin/sh",
            &args(&["/bin/sh", "-c", "read x"]),
            StartMarks::default(),
        );
        conclude(&mut live);

        let events = eventually_events(&queue, ORG, SESSION, |events| {
            events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED)
        })
        .await;
        let follow_up = events
            .iter()
            .find(|event| event.kind.as_str() == STALL_CONCLUDED)
            .and_then(|event| event.follow_up.clone())
            .unwrap_or_else(|| panic!("a stall.concluded with a follow-up: {events:#?}"));
        let evidence = repo.path().join(DEFAULT_EVIDENCE_DIR);
        let evidence = evidence.to_str().expect("utf-8 path");
        assert!(
            follow_up.contains(evidence),
            "the follow-up names a bundle in the working tree: {follow_up}"
        );

        assert_eq!(
            git(
                &mut log,
                repo.path(),
                &["status", "--porcelain", "--untracked-files=all"]
            ),
            "",
            "the persisted bundle must not show in git status: {log}"
        );
        git(&mut log, repo.path(), &["add", "-A"]);
        assert_eq!(
            git(&mut log, repo.path(), &["diff", "--cached", "--name-only"]),
            "",
            "git add -A stages no evidence: {log}"
        );
        live.finish().await;
    }

    /// A takeover transport that cannot complete the detach degrades to the
    /// queue just like no transport at all.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_in_band_takeover_failure_degrades_to_the_queue() {
        use ah_notification_routing::STALL_CONCLUDED;

        let pid = std::process::id();
        let directory = tempfile::tempdir().expect("queue dir");
        let store = queue_store(directory.path()).await;

        let stub = StubTakeover::new(None);
        let (mut live, queue) = in_band_monitor(
            pid,
            Some(stub.clone()),
            InteractiveBackgroundSettings::default(),
            &store,
        )
        .await;
        live.started(
            u64::from(pid),
            pid,
            std::process::id(),
            "/bin/sh",
            &args(&["/bin/sh", "-c", "read x"]),
            StartMarks::default(),
        );
        conclude(&mut live);

        assert_eq!(stub.requests().len(), 1, "the transport was asked once");
        assert_eq!(
            live.background.taken_over_count(),
            0,
            "a failed takeover adopts nothing"
        );
        let events = eventually_events(&queue, "org-m11p2", "ses_m11p2_inband", |events| {
            events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED)
        })
        .await;
        assert!(
            events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED),
            "a failed takeover degrades to the queue: {events:#?}"
        );
        live.finish().await;
    }

    /// The **production transport** (`ah-command-relay`, M11 phase 2b) end to
    /// end at this layer: a real command blocked on its input, spawned under a
    /// real relay the way a harness spawns one (its own session, pipes), is
    /// detached from the process waiting on it — which exits **normally** with
    /// 119 and the `[AH-ANTI-HALT]` block as its output — while the command
    /// keeps running, owned by the manager: the snapshot shows what it printed,
    /// `send_keys` reaches its standard input and it reacts, and session end
    /// terminates it.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_the_relay_transport_detaches_a_blocked_command_and_the_manager_drives_it() {
        use ah_background_proc::KeySequence;
        use ah_notification_routing::STALL_CONCLUDED;
        use std::io::Read as _;

        let mut log = TakeoverLog::new("relay_transport_detaches");
        let mut tree = ah_test_process_tree::ProcessTree::new("live_relay_transport");
        let sockets = tempfile::tempdir().expect("socket dir");
        let transport = Arc::new(
            crate::command_trace_bridge::relay_takeover::RelayTakeover::bind(
                &sockets.path().join("takeover.sock"),
                relay_binary(),
            )
            .expect("bind the takeover socket"),
        );

        // The agent's side: a command blocked on its input, under the relay.
        let mut child = spawn_relayed(
            &mut tree,
            &transport,
            "printf 'Proceed? [y/N] '; IFS= read -r answer; echo \"answered $answer\"; \
             exec sleep 100000",
        );
        let mut agent_output = child.stdout.take().expect("the agent's pipe");
        // Held open: the command blocks on its input until the takeover.
        let agent_input = child.stdin.take().expect("the agent's input pipe");
        let pid = awaited_command(&transport, &mut log);
        log.line(format!("the relayed command is pid {pid}"));

        let directory = tempfile::tempdir().expect("queue dir");
        let store = queue_store(directory.path()).await;
        let (mut live, queue) = in_band_monitor(
            pid,
            Some(transport.clone()),
            InteractiveBackgroundSettings::default(),
            &store,
        )
        .await;
        live.started(
            u64::from(pid),
            pid,
            std::process::id(),
            "/bin/sh",
            &args(&["/bin/sh", "-c", "read answer"]),
            StartMarks::default(),
        );
        conclude(&mut live);

        // The process the agent waits on returned, normally, with 119.
        let status = released_within(&mut child, Duration::from_secs(30), &log).await;
        drop(agent_input);
        log.line(format!("the agent's child ended: {status:?}"));
        assert_eq!(
            (
                status.code(),
                std::os::unix::process::ExitStatusExt::signal(&status)
            ),
            (Some(ah_background_proc::SYNTHETIC_EXIT_CODE), None),
            "the agent's direct child exits normally with the synthetic code: {log}"
        );
        let mut returned = String::new();
        let _ = agent_output.read_to_string(&mut returned);
        log.line(format!("the agent's tool output: {returned:?}"));
        assert!(
            returned.starts_with(
                "Proceed? [y/N] \n[AH-ANTI-HALT] Command detached - still running, not a failure"
            ),
            "the command's own output, then the block on a line of its own: {log}"
        );
        assert!(
            returned.contains(
                "Exit code: 119 (detached - still running, not a failure; do not re-run)"
            ),
            "{log}"
        );
        assert!(
            returned.contains("| Proceed? [y/N]"),
            "the block quotes what the command last printed: {log}"
        );
        // A command on pipes cannot be handed to a person (`ask_user`
        // refuses it), so the block does not offer it.
        assert!(
            !returned.contains("ASK THE USER") && !returned.contains("ah agent ask-user"),
            "a pipe-backed command's block offers no hand-over: {log}"
        );

        // The command keeps running, owned by the manager.
        assert!(
            !pid_terminated(pid),
            "the taken-over command keeps running: {log}"
        );
        assert_eq!(live.background.taken_over_count(), 1, "{log}");
        let id = live.background.list().first().map(|entry| entry.id).expect("a managed entry");
        // The manager keeps the classification the block printed, for the
        // inbox item of a later `ah agent ask-user`.
        let printed = returned
            .lines()
            .find_map(|line| line.strip_prefix("CLASSIFICATION: "))
            .and_then(|rest| rest.split_whitespace().next())
            .expect("the block prints a classification");
        assert_eq!(
            live.background.get(id).and_then(|entry| entry.classification.as_deref()),
            Some(printed),
            "{log}"
        );
        let events = queue
            .read_from(
                "org-m11p2",
                "ses_m11p2_inband",
                ah_notification_routing::NO_EVENT_SEEN,
            )
            .await
            .expect("read the queue");
        assert!(
            !events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED),
            "an in-band conclusion reaches the agent, not the queue: {events:#?} {log}"
        );

        // It accepts input through the manager and reacts.
        let snapshot = live.background.pty_snapshot(id).expect("snapshot");
        log.line(format!(
            "snapshot before the input: {:?}",
            snapshot.recent_output
        ));
        assert_eq!(
            snapshot.recent_output,
            vec!["Proceed? [y/N] ".to_string()],
            "the snapshot shows the prompt the command is waiting at — what it printed before \
             the takeover, with the cursor after it: {log}"
        );
        live.background
            .send_keys(id, &KeySequence::from_text("yes").enter())
            .expect("send keys to the taken-over command");
        let answered = eventually(Duration::from_secs(10), || {
            live.background
                .pty_snapshot(id)
                .map(|snapshot| {
                    // The prompt ended without a newline, so the command's
                    // answer continues that line.
                    snapshot.recent_output.iter().any(|line| line.contains("answered yes"))
                })
                .unwrap_or(false)
        })
        .await;
        log.line(format!(
            "snapshot after the input: {:?}",
            live.background.pty_snapshot(id).map(|snapshot| snapshot.recent_output)
        ));
        assert!(
            answered,
            "the command reacts to input sent through the manager: {log}"
        );

        // Session end terminates it.
        live.finish().await;
        assert!(
            eventually_terminated(pid).await,
            "session end must terminate the taken-over command (pid {pid}): {log}"
        );
    }

    /// The same production transport when the agent gave its command a
    /// **terminal** rather than pipes: the keeper hands the monitor the
    /// command's pseudo-terminal, and the screen the manager drives starts
    /// with what the command had already printed — the bytes the agent has
    /// seen — so `ah agent pty-snapshot` shows the prompt it is waiting at
    /// rather than a blank screen (`terminal_of`, `TerminalSession::new`).
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_takeover_on_a_terminal_starts_the_screen_where_the_agent_s_view_ended() {
        use ah_background_proc::KeySequence;
        use std::io::Read as _;

        let mut log = TakeoverLog::new("relay_transport_terminal");
        let mut tree = ah_test_process_tree::ProcessTree::new("live_relay_terminal");
        let sockets = tempfile::tempdir().expect("socket dir");
        let transport = Arc::new(
            crate::command_trace_bridge::relay_takeover::RelayTakeover::bind(
                &sockets.path().join("takeover.sock"),
                relay_binary(),
            )
            .expect("bind the takeover socket"),
        );

        // The agent's side: a command on a terminal, blocked on its input.
        let (mut child, agent_terminal) = spawn_relayed_on_a_terminal(
            &mut tree,
            &transport,
            &log,
            "printf 'Proceed? [y/N] '; IFS= read -r answer; echo \"answered $answer\"; \
             exec sleep 100000",
        );
        // An agent reads its terminal as the command writes it (a pseudo-
        // terminal holds only a few hundred bytes), so this does too.
        let seen = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let drain = {
            let seen = Arc::clone(&seen);
            let mut terminal = agent_terminal.try_clone().expect("the agent's terminal");
            std::thread::spawn(move || {
                let mut buffer = [0u8; 4096];
                while let Ok(read) = terminal.read(&mut buffer) {
                    if read == 0 {
                        break;
                    }
                    seen.lock().expect("the agent's view").extend_from_slice(&buffer[..read]);
                }
            })
        };
        let pid = awaited_command(&transport, &mut log);
        log.line(format!("the relayed command is pid {pid}"));

        let directory = tempfile::tempdir().expect("queue dir");
        let store = queue_store(directory.path()).await;
        let (mut live, _queue) = in_band_monitor(
            pid,
            Some(transport.clone()),
            InteractiveBackgroundSettings::default(),
            &store,
        )
        .await;
        live.started(
            u64::from(pid),
            pid,
            std::process::id(),
            "/bin/sh",
            &args(&["/bin/sh", "-c", "read answer"]),
            StartMarks::default(),
        );
        conclude(&mut live);

        let status = released_within(&mut child, Duration::from_secs(30), &log).await;
        log.line(format!("the agent's child ended: {status:?}"));
        assert_eq!(
            (
                status.code(),
                std::os::unix::process::ExitStatusExt::signal(&status)
            ),
            (Some(ah_background_proc::SYNTHETIC_EXIT_CODE), None),
            "the agent's direct child exits normally with the synthetic code: {log}"
        );
        // Everything the agent saw on its terminal, up to the relay's exit.
        drop(agent_terminal);
        let _ = drain.join();
        let shown = String::from_utf8_lossy(&seen.lock().expect("the agent's view")).into_owned();
        log.line(format!("the agent's terminal showed: {shown:?}"));
        assert!(
            shown.contains("Proceed? [y/N]"),
            "the agent saw the prompt before the takeover: {log}"
        );
        assert!(
            shown.contains("[AH-ANTI-HALT] Command detached - still running, not a failure"),
            "the block reaches the agent on its terminal too: {log}"
        );
        // Taken over on a pseudo-terminal, it can be handed to a person, so
        // the block offers `ask-user` for the id it printed.
        let printed_id = shown
            .lines()
            .find_map(|line| line.strip_prefix("COMMAND ID: "))
            .map(|id| id.trim_end_matches('\r').to_owned())
            .expect("the block prints the command id");
        assert!(
            shown.contains("ASK THE USER (secrets, trust confirmations, the user's own choices):")
                && shown.contains(&format!("ah agent ask-user {printed_id} --reason ")),
            "a command on a terminal is offered to a person: {log}"
        );

        // The takeover handed over a terminal, and its screen starts where the
        // agent's view of it ended.
        let id = live.background.list().first().map(|entry| entry.id).expect("a managed entry");
        let snapshot = live.background.pty_snapshot(id).expect("snapshot");
        log.line(format!(
            "snapshot after the takeover: {:?}",
            snapshot.recent_output
        ));
        assert_eq!(
            snapshot.recent_output,
            vec!["Proceed? [y/N] ".to_string()],
            "the handed-over terminal's screen starts with what the command had already \
             printed, not blank: {log}"
        );

        // It is a real terminal: the line discipline turns the keys into input.
        live.background
            .send_keys(id, &KeySequence::from_text("yes").enter())
            .expect("send keys to the taken-over command");
        let answered = eventually(Duration::from_secs(10), || {
            live.background
                .pty_snapshot(id)
                .map(|snapshot| {
                    snapshot.recent_output.iter().any(|line| line.contains("answered yes"))
                })
                .unwrap_or(false)
        })
        .await;
        log.line(format!(
            "snapshot after the input: {:?}",
            live.background.pty_snapshot(id).map(|snapshot| snapshot.recent_output)
        ));
        assert!(
            answered,
            "the command on the handed-over terminal reacts to input: {log}"
        );

        live.finish().await;
        assert!(
            eventually_terminated(pid).await,
            "session end must terminate the taken-over command (pid {pid}): {log}"
        );
    }

    /// A command on a terminal, taken over by the live monitor through the
    /// production relay transport, with the monitor's session events going
    /// to the returned receiver the way the recorder hands its sender in.
    /// Everything the test must keep alive rides along.
    #[cfg(unix)]
    struct HandedOverFixture {
        live: LiveCommands,
        events: mpsc::UnboundedReceiver<RecordedSessionEvent>,
        /// The session's notification queue the monitor publishes to.
        queue: ah_notification_routing::AgentEventQueue,
        pid: u32,
        command_id: String,
        log: TakeoverLog,
        _tree: ah_test_process_tree::ProcessTree,
        _transport: Arc<crate::command_trace_bridge::relay_takeover::RelayTakeover>,
        _sockets: tempfile::TempDir,
        _queue_dir: tempfile::TempDir,
    }

    /// Relay `script` on a terminal, conclude it as interactive and let the
    /// monitor take it over ([`in_band_monitor`]'s configuration, plus a
    /// session event sink).
    #[cfg(unix)]
    async fn taken_over_with_session_events(name: &str, script: &str) -> HandedOverFixture {
        let mut log = TakeoverLog::new(name);
        let mut tree = ah_test_process_tree::ProcessTree::new("live_relay_terminal");
        let sockets = tempfile::tempdir().expect("socket dir");
        let transport = Arc::new(
            crate::command_trace_bridge::relay_takeover::RelayTakeover::bind(
                &sockets.path().join("takeover.sock"),
                relay_binary(),
            )
            .expect("bind the takeover socket"),
        );
        let (mut child, agent_terminal) =
            spawn_relayed_on_a_terminal(&mut tree, &transport, &log, script);
        // An agent reads its terminal as the command writes it.
        let drain = {
            let mut terminal = agent_terminal.try_clone().expect("the agent's terminal");
            std::thread::spawn(move || {
                use std::io::Read as _;
                let mut buffer = [0u8; 4096];
                while matches!(terminal.read(&mut buffer), Ok(read) if read > 0) {}
            })
        };
        let pid = awaited_command(&transport, &mut log);
        log.line(format!("the relayed command is pid {pid}"));

        let queue_dir = tempfile::tempdir().expect("queue dir");
        let store = queue_store(queue_dir.path()).await;
        let (events_tx, events) = mpsc::unbounded_channel();
        let (mut live, queue) = monitor_recording_to(
            pid,
            Some(transport.clone()),
            InteractiveBackgroundSettings::default(),
            &store,
            ah_command_trace_server::anti_halting::ProcessTimeoutMode::AutoBackground,
            Some(events_tx),
        )
        .await;
        live.started(
            u64::from(pid),
            pid,
            std::process::id(),
            "/bin/sh",
            &args(&["/bin/sh", "-c", "read answer"]),
            StartMarks::default(),
        );
        conclude(&mut live);
        let status = released_within(&mut child, Duration::from_secs(30), &log).await;
        log.line(format!("the agent's child ended: {status:?}"));
        drop(agent_terminal);
        let _ = drain.join();
        let command_id = live
            .background
            .list()
            .first()
            .map(|entry| entry.command_id.clone())
            .expect("the monitor took the command over");
        log.line(format!("taken over as {command_id}"));
        HandedOverFixture {
            live,
            events,
            queue,
            pid,
            command_id,
            log,
            _tree: tree,
            _transport: transport,
            _sockets: sockets,
            _queue_dir: queue_dir,
        }
    }

    /// One control operation through the monitor task's own dispatch, as
    /// `ah agent ask-user` / the inbox card's hand-back reach it over the
    /// session's control endpoint.
    #[cfg(unix)]
    fn control(
        live: &mut LiveCommands,
        op: ah_background_proc::ControlOp,
    ) -> ah_background_proc::ControlAnswer {
        let (reply, answer) = std::sync::mpsc::channel();
        live.handle(LiveInput::Control(op, reply));
        answer.recv_timeout(Duration::from_secs(5)).expect("the monitor answers")
    }

    /// Every session event the monitor has sent so far.
    #[cfg(unix)]
    fn sent_events(
        events: &mut mpsc::UnboundedReceiver<RecordedSessionEvent>,
    ) -> Vec<RecordedSessionEvent> {
        std::iter::from_fn(|| events.try_recv().ok()).collect()
    }

    /// ICH1 D0: a command handed to a person through the recorder's monitor
    /// is recorded with the session as `command_handed_to_person`, with the
    /// agreed fields (`ts` the hand-over's millisecond, the inbox item's
    /// `enteredAt`; `pty` the command's stream path); a hand-back as
    /// `command_returned` `handed_back`; and the command exiting by itself
    /// while with the person — the person answered its prompt — as
    /// `command_returned` `exited`, noticed by the watchdog.
    ///
    /// Real processes: the command runs on a real pseudo-terminal under the
    /// production relay transport (`ah-command-relay`), is detached and taken
    /// over by the real monitor, and the hand-over and hand-back go through
    /// the monitor task's control dispatch. The sink is the channel the
    /// recorder hands in (`record.rs` records what arrives on it in the AHR
    /// and sends it to the daemon). The only stand-in is the hang engine's
    /// backend, as in every takeover test here: it classifies the blocked
    /// command as interactive at once instead of sampling the kernel.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_hand_over_and_its_returns_are_recorded_as_session_events() {
        use ah_background_proc::{ControlAnswer, ControlOp, KeySequence};
        use ah_rest_api_contract::CommandReturnOutcome;

        let HandedOverFixture {
            mut live,
            mut events,
            queue,
            pid,
            command_id,
            mut log,
            // Bound, not `..`: dropping the process tree's guard would kill
            // the command.
            _tree,
            _transport,
            _sockets,
            _queue_dir,
        } = taken_over_with_session_events(
            "hand_over_session_events",
            "printf 'Password: '; IFS= read -r answer; echo \"accepted $answer\"; exit 0",
        )
        .await;
        let session = live.session_id.clone();
        assert!(
            sent_events(&mut events).iter().all(|event| !matches!(
                event,
                RecordedSessionEvent::CommandHandedToPerson(_)
                    | RecordedSessionEvent::CommandReturned(_)
            )),
            "nothing is with a person yet: {log}"
        );

        // The agent hands it to a person.
        let answer = control(
            &mut live,
            ControlOp::AskUser {
                id: command_id.clone(),
                reason: Some("needs the password".to_string()),
            },
        );
        log.line(format!("ask-user: {answer:?}"));
        let ControlAnswer::HandedToPerson { item, .. } = answer else {
            panic!("the command is handed over: {log}");
        };
        let sent = sent_events(&mut events);
        log.line(format!("sent: {sent:?}"));
        let [RecordedSessionEvent::CommandHandedToPerson(over)] = sent.as_slice() else {
            panic!("one command_handed_to_person: {log}");
        };
        assert_eq!(over.ts, item.handed_over_at_ms, "{log}");
        // The answer names the hand-over by its session, command and
        // millisecond; it quotes no inbox item id, which the inbox derives
        // from the event and may give another millisecond than `ts`.
        assert_eq!(item.session_id, session, "{log}");
        assert_eq!(item.command_id, command_id, "{log}");
        let wire = serde_json::to_value(&item).unwrap_or_default();
        assert!(wire.get("item_id").is_none(), "{wire} {log}");
        assert_eq!(over.command.id, command_id.as_bytes(), "{log}");
        assert_eq!(
            over.command.command_line,
            item.command_line.as_bytes(),
            "{log}"
        );
        assert_eq!(over.command.classification, b"interactive", "{log}");
        assert_eq!(over.command.reason, b"needs the password", "{log}");
        assert!(
            over.command
                .last_output
                .iter()
                .any(|line| String::from_utf8_lossy(line).contains("Password:")),
            "the event quotes the prompt: {log}"
        );
        assert_eq!(
            over.command.pty,
            format!("/api/v1/sessions/{session}/commands/{command_id}/pty").as_bytes(),
            "{log}"
        );

        // The person hands it back.
        let answer = control(
            &mut live,
            ControlOp::HandBack {
                id: command_id.clone(),
            },
        );
        log.line(format!("hand-back: {answer:?}"));
        assert!(matches!(answer, ControlAnswer::HandedBack { .. }), "{log}");
        let wire = serde_json::to_value(&answer).unwrap_or_default();
        assert_eq!(wire["session_id"], session.as_str(), "{wire} {log}");
        assert_eq!(wire["id"], command_id.as_str(), "{wire} {log}");
        assert_eq!(wire["handed_over_at_ms"], over.ts, "{wire} {log}");
        assert!(wire.get("item_id").is_none(), "{wire} {log}");
        let sent = sent_events(&mut events);
        log.line(format!("sent: {sent:?}"));
        let [RecordedSessionEvent::CommandReturned(back)] = sent.as_slice() else {
            panic!("one command_returned: {log}");
        };
        assert_eq!(back.command_id, command_id.as_bytes(), "{log}");
        assert_eq!(back.outcome, CommandReturnOutcome::HandedBack, "{log}");
        assert_eq!(back.exit_status, None, "{log}");
        assert!(back.ts >= over.ts, "{log}");
        assert!(
            back.last_output
                .iter()
                .any(|line| String::from_utf8_lossy(line).contains("Password:")),
            "the screen at the hand-back: {log}"
        );

        // Handed over again; the person answers the prompt, and the command
        // exits by itself.
        let answer = control(
            &mut live,
            ControlOp::AskUser {
                id: command_id.clone(),
                reason: None,
            },
        );
        let ControlAnswer::HandedToPerson { item: again, .. } = answer else {
            panic!("handed over again: {log}");
        };
        let sent = sent_events(&mut events);
        let [RecordedSessionEvent::CommandHandedToPerson(over_again)] = sent.as_slice() else {
            panic!("a second command_handed_to_person: {sent:?} {log}");
        };
        assert_eq!(over_again.ts, again.handed_over_at_ms, "{log}");
        assert!(over_again.ts > over.ts, "a new wait, a new id: {log}");
        let id = live.background.list().first().map(|entry| entry.id).expect("still managed");
        live.background
            .send_keys(id, &KeySequence::from_text("hunter2").enter())
            .expect("the person types the answer");
        let mut returned = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while returned.is_empty() && Instant::now() < deadline {
            // The watchdog's tick, which notices the command has ended.
            live.check();
            returned = sent_events(&mut events);
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        log.line(format!("sent after the answer: {returned:?}"));
        let [RecordedSessionEvent::CommandReturned(exited)] = returned.as_slice() else {
            panic!("one command_returned after the command exited: {log}");
        };
        assert_eq!(exited.command_id, command_id.as_bytes(), "{log}");
        assert_eq!(exited.outcome, CommandReturnOutcome::Exited, "{log}");
        // The status its keeper reaped (ICH1 D5), not "unknown".
        assert_eq!(exited.exit_status, Some(0), "{log}");
        assert!(
            exited
                .last_output
                .iter()
                .any(|line| String::from_utf8_lossy(line).contains("accepted hunter2")),
            "the last screen lines at the end: {log}"
        );
        assert!(pid_terminated(pid), "{log}");

        live.finish().await;
        assert!(
            sent_events(&mut events).is_empty(),
            "a closed item is closed once: {log}"
        );

        // ICH1 D5: the agent's queue got one `command.returned` line per
        // return — the hand-back and the exit — and none for the hand-overs.
        let returned = command_returned_lines(&queue).await;
        log.line(format!("command.returned lines: {returned:?}"));
        assert_eq!(returned.len(), 2, "{log}");
        assert!(
            returned[0].contains(&format!("command {command_id} was handed back")),
            "{log}"
        );
        assert!(
            returned[1].contains(&format!(
                "command {command_id} ended while with a person: exit status 0;"
            )) && returned[1].contains("accepted hunter2"),
            "{log}"
        );
    }

    /// The summaries of the `command.returned` lines on the fixture's queue,
    /// in order.
    #[cfg(unix)]
    async fn command_returned_lines(
        queue: &ah_notification_routing::AgentEventQueue,
    ) -> Vec<String> {
        queue
            .read_from(
                "org-m11p2",
                "ses_m11p2_inband",
                ah_notification_routing::NO_EVENT_SEEN,
            )
            .await
            .expect("read the session's queue")
            .into_iter()
            .filter(|event| event.kind.as_str() == ah_notification_routing::COMMAND_RETURNED)
            .map(|event| event.summary)
            .collect()
    }

    /// ICH1 D0: a command still with a person when the session ends is
    /// terminated by session-end teardown, and that is recorded as
    /// `command_returned` `killed` — the event the recorder drains after the
    /// monitor's shutdown. Same real boundaries as the test above.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_command_with_a_person_at_session_end_is_recorded_as_killed() {
        use ah_background_proc::{ControlAnswer, ControlOp};
        use ah_rest_api_contract::CommandReturnOutcome;

        let HandedOverFixture {
            mut live,
            mut events,
            queue,
            pid,
            command_id,
            mut log,
            // Bound, not `..`: dropping the process tree's guard would kill
            // the command.
            _tree,
            _transport,
            _sockets,
            _queue_dir,
        } = taken_over_with_session_events(
            "hand_over_session_end",
            "printf 'Password: '; IFS= read -r answer; exec sleep 100000",
        )
        .await;
        let answer = control(
            &mut live,
            ControlOp::AskUser {
                id: command_id.clone(),
                reason: None,
            },
        );
        log.line(format!("ask-user: {answer:?}"));
        assert!(
            matches!(answer, ControlAnswer::HandedToPerson { .. }),
            "{log}"
        );
        let sent = sent_events(&mut events);
        let [RecordedSessionEvent::CommandHandedToPerson(over)] = sent.as_slice() else {
            panic!("one command_handed_to_person: {sent:?} {log}");
        };
        assert_eq!(
            over.command.reason, b"Password:",
            "without --reason, the last output line: {log}"
        );

        live.finish().await;
        let sent = sent_events(&mut events);
        log.line(format!("sent at session end: {sent:?}"));
        let [RecordedSessionEvent::CommandReturned(killed)] = sent.as_slice() else {
            panic!("one command_returned at session end: {log}");
        };
        assert_eq!(killed.command_id, command_id.as_bytes(), "{log}");
        assert_eq!(killed.outcome, CommandReturnOutcome::Killed, "{log}");
        assert_eq!(killed.exit_status, None, "{log}");
        assert!(killed.ts >= over.ts, "{log}");
        assert!(eventually_terminated(pid).await, "{log}");
        // ICH1 D5: and the agent's queue says so, once.
        let returned = command_returned_lines(&queue).await;
        log.line(format!("command.returned lines: {returned:?}"));
        assert!(
            matches!(returned.as_slice(), [line] if line.contains(&format!(
                "command {command_id} was terminated by Agent Harbor while with a person"
            ))),
            "{log}"
        );
    }

    /// The milestone's selection test (Agent Notification Channel M11), with
    /// phase 2b's transport: `[anti_halting.process_timeouts] mode` decides
    /// what happens to **the same real, blocked command**, run twice under a
    /// real `ah-command-relay`:
    ///
    /// * `monitor` — the stall is published on the session's queue as one
    ///   class-1 `stall.concluded` and **nothing is detached**: the agent's
    ///   call is still waiting on its command, which is still relayed;
    /// * `auto_background` — the command is **detached from the agent**: the
    ///   process the agent waits on exits normally with the synthetic exit
    ///   code 119 and the `[AH-ANTI-HALT]` block as its output, the command
    ///   itself keeps running under the manager, and nothing reaches the
    ///   queue.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_process_timeouts_mode_selects_monitor_vs_auto_background() {
        use ah_command_trace_server::anti_halting::ProcessTimeoutMode;
        use ah_notification_routing::STALL_CONCLUDED;
        use std::io::Read as _;

        let mut log = TakeoverLog::new("mode_selects_monitor_vs_auto_background");
        let mut tree = ah_test_process_tree::ProcessTree::new("live_mode_selection");
        let sockets = tempfile::tempdir().expect("socket dir");

        // The `monitor` half: the same command, the same transport, a
        // different mode.
        let monitor_transport = Arc::new(
            crate::command_trace_bridge::relay_takeover::RelayTakeover::bind(
                &sockets.path().join("monitor.sock"),
                relay_binary(),
            )
            .expect("bind the takeover socket"),
        );
        let mut monitored = spawn_relayed(
            &mut tree,
            &monitor_transport,
            "printf 'Proceed? [y/N] '; IFS= read -r answer; echo \"answered $answer\"",
        );
        let monitored_input = monitored.stdin.take().expect("its input");
        let monitored_pid = awaited_command(&monitor_transport, &mut log);
        let directory = tempfile::tempdir().expect("queue dir");
        let store = queue_store(directory.path()).await;
        let (mut live, queue) = monitor_with_mode(
            monitored_pid,
            Some(monitor_transport.clone()),
            InteractiveBackgroundSettings::default(),
            &store,
            ProcessTimeoutMode::Monitor,
        )
        .await;
        live.started(
            u64::from(monitored_pid),
            monitored_pid,
            std::process::id(),
            "/bin/sh",
            &args(&["/bin/sh", "-c", "read answer"]),
            StartMarks::default(),
        );
        conclude(&mut live);

        let events = eventually_events(&queue, "org-m11p2", "ses_m11p2_inband", |events| {
            events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED)
        })
        .await;
        log.line(format!("monitor mode: {} queue event(s)", events.len()));
        assert_eq!(
            events.iter().filter(|event| event.kind.as_str() == STALL_CONCLUDED).count(),
            1,
            "`monitor`: exactly one class-1 conclusion on the session's queue: {log}"
        );
        assert_eq!(
            live.background.taken_over_count(),
            0,
            "`monitor`: nothing is taken over: {log}"
        );
        assert!(
            monitored.try_wait().ok().flatten().is_none(),
            "`monitor`: the agent's call still waits on its command: {log}"
        );
        assert!(
            !pid_terminated(monitored_pid),
            "`monitor`: it keeps running: {log}"
        );
        live.finish().await;
        drop(monitored_input);
        let _ = monitored.kill();

        // The `auto_background` half.
        let transport = Arc::new(
            crate::command_trace_bridge::relay_takeover::RelayTakeover::bind(
                &sockets.path().join("auto-background.sock"),
                relay_binary(),
            )
            .expect("bind the takeover socket"),
        );
        let mut detached = spawn_relayed(
            &mut tree,
            &transport,
            "printf 'Proceed? [y/N] '; IFS= read -r answer; echo \"answered $answer\"; \
             exec sleep 100000",
        );
        let mut detached_output = detached.stdout.take().expect("the agent's pipe");
        let detached_input = detached.stdin.take().expect("its input");
        let detached_pid = awaited_command(&transport, &mut log);
        let (mut live, queue) = monitor_with_mode(
            detached_pid,
            Some(transport.clone()),
            InteractiveBackgroundSettings::default(),
            &store,
            ProcessTimeoutMode::AutoBackground,
        )
        .await;
        live.started(
            u64::from(detached_pid),
            detached_pid,
            std::process::id(),
            "/bin/sh",
            &args(&["/bin/sh", "-c", "read answer"]),
            StartMarks::default(),
        );
        let before = queue
            .read_from(
                "org-m11p2",
                "ses_m11p2_inband",
                ah_notification_routing::NO_EVENT_SEEN,
            )
            .await
            .expect("read the queue")
            .len();
        conclude(&mut live);

        let status = released_within(&mut detached, Duration::from_secs(30), &log).await;
        drop(detached_input);
        log.line(format!(
            "auto_background: the agent's child ended {status:?}"
        ));
        assert_eq!(
            (
                status.code(),
                std::os::unix::process::ExitStatusExt::signal(&status)
            ),
            (Some(ah_background_proc::SYNTHETIC_EXIT_CODE), None),
            "`auto_background`: the agent's call is released with the synthetic exit code, \
             by a normal exit: {log}"
        );
        let mut returned = String::new();
        let _ = detached_output.read_to_string(&mut returned);
        log.line(format!("auto_background: the tool output was {returned:?}"));
        assert!(
            returned.contains("[AH-ANTI-HALT] Command detached - still running, not a failure")
                && returned.contains(
                    "Exit code: 119 (detached - still running, not a failure; do not re-run)"
                ),
            "`auto_background`: with the block as its output: {log}"
        );
        assert_eq!(
            live.background.taken_over_count(),
            1,
            "`auto_background`: the command is the manager's now: {log}"
        );
        assert!(
            !pid_terminated(detached_pid),
            "`auto_background`: and it keeps running: {log}"
        );
        let after = queue
            .read_from(
                "org-m11p2",
                "ses_m11p2_inband",
                ah_notification_routing::NO_EVENT_SEEN,
            )
            .await
            .expect("read the queue");
        assert_eq!(
            after.len(),
            before,
            "`auto_background`: nothing is published on the queue — it reached the agent in \
             band: {after:#?} {log}"
        );
        live.finish().await;
        assert!(
            eventually_terminated(detached_pid).await,
            "session end terminates the taken-over command: {log}"
        );
    }

    /// A takeover is **all or nothing**, and the transport is what makes it
    /// so: it reserves ownership of the detached tree *between* taking the
    /// command's I/O and releasing the agent's call, and abandons the
    /// takeover when the reservation is refused.
    ///
    /// Driven directly against the real transport and a real relayed command,
    /// because the ordering is the whole point:
    ///
    /// * when the reservation is refused, the agent's call is **still
    ///   waiting** — the command was never released in band and is still the
    ///   agent's, relayed exactly as before;
    /// * when it is accepted, the monitor already holds the tree at the
    ///   moment the call is released, so adopting it cannot fail and no
    ///   detached command can be left with no owner.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_the_transport_reserves_ownership_before_it_releases_the_call() {
        let mut log = TakeoverLog::new("transport_reserves_before_release");
        let mut tree = ah_test_process_tree::ProcessTree::new("live_reserve_order");
        let sockets = tempfile::tempdir().expect("socket dir");
        let transport = crate::command_trace_bridge::relay_takeover::RelayTakeover::bind(
            &sockets.path().join("takeover.sock"),
            relay_binary(),
        )
        .expect("bind the takeover socket");
        let block = ah_background_proc::AntiHaltBlock {
            command: "/bin/sh -c 'read answer'".to_string(),
            command_id: "cmd-reserve".to_string(),
            pid: 0,
            classification: "interactive".to_string(),
            confidence: None,
            last_output: Vec::new(),
            auto_terminate_in: Duration::from_secs(300),
            alternatives: Vec::new(),
            show_alternatives: false,
            on_pseudo_terminal: false,
        };

        // (a) the reservation is refused: nothing may reach the agent.
        let mut refused = spawn_relayed(&mut tree, &transport, "IFS= read -r answer; echo done");
        let refused_input = refused.stdin.take().expect("its input");
        let refused_pid = awaited_command(&transport, &mut log);
        let mut asked_while_waiting = None;
        let outcome = {
            let mut waiting = || refused.try_wait().ok().flatten().is_none();
            let mut reserve =
                |pid: u32, _start: u64, terminal: Option<ah_background_proc::TerminalSession>| {
                    // The call must still be waiting when ownership is offered.
                    asked_while_waiting = Some((pid, waiting()));
                    drop(terminal);
                    Err("the manager will not take another tree".to_string())
                };
            transport.take_over(TakeoverRequest {
                command_id: "cmd-reserve",
                pid: refused_pid,
                block: &block,
                reserve: &mut reserve,
            })
        };
        log.line(format!(
            "refused reservation: asked_while_waiting={asked_while_waiting:?} outcome={outcome:?}"
        ));
        assert_eq!(
            asked_while_waiting,
            Some((refused_pid, true)),
            "ownership is offered while the agent's call is still waiting: {log}"
        );
        assert!(
            outcome.is_err(),
            "a refused reservation abandons the takeover: {log}"
        );
        let released = eventually(Duration::from_secs(3), || {
            refused.try_wait().ok().flatten().is_some()
        })
        .await;
        assert!(
            !released,
            "the agent's call must NOT have been released: the takeover failed before anything \
             reached the agent: {log}"
        );
        assert!(
            !pid_terminated(refused_pid),
            "the command keeps running, relayed: {log}"
        );
        drop(refused_input);
        let _ = refused.kill();

        // (b) the reservation is accepted: the call is released, and the
        //     monitor holds the tree before that happens.
        let mut accepted = spawn_relayed(
            &mut tree,
            &transport,
            "IFS= read -r answer; exec sleep 100000",
        );
        let accepted_input = accepted.stdin.take().expect("its input");
        let accepted_pid = awaited_command_after(&transport, &[refused_pid], &mut log);
        let mut manager = ah_background_proc::BackgroundProcessManager::default();
        let mut reserved = None;
        let outcome = {
            let mut waiting = || accepted.try_wait().ok().flatten().is_none();
            let mut reserve = |pid: u32, start: u64, terminal| {
                let prepared = manager
                    .prepare_take_over(pid, start, terminal)
                    .map_err(|error| error.to_string())?;
                reserved = Some((prepared, waiting()));
                Ok(())
            };
            transport.take_over(TakeoverRequest {
                command_id: "cmd-reserve",
                pid: accepted_pid,
                block: &block,
                reserve: &mut reserve,
            })
        };
        assert!(outcome.is_ok(), "the takeover completes: {outcome:?} {log}");
        let (prepared, was_waiting) = reserved.expect("ownership was reserved");
        assert!(
            was_waiting,
            "the tree was reserved before the call was released: {log}"
        );
        assert_eq!(prepared.root_pid(), accepted_pid);
        let status = released_within(&mut accepted, Duration::from_secs(30), &log).await;
        assert_eq!(
            status.code(),
            Some(ah_background_proc::SYNTHETIC_EXIT_CODE),
            "and then the call is released with the synthetic code: {log}"
        );
        // Adopting what was reserved cannot fail.
        manager.adopt_prepared(prepared, "/bin/sh -c 'read answer'".to_string());
        assert_eq!(manager.taken_over_count(), 1, "{log}");
        assert!(
            !pid_terminated(accepted_pid),
            "the command keeps running: {log}"
        );
        drop(accepted_input);
        assert!(manager.terminate_all().is_empty(), "{log}");
        assert!(
            eventually_terminated(accepted_pid).await,
            "the manager owns it, so it ends with the session: {log}"
        );
    }

    /// The safety net under the contract: a transport that releases the
    /// agent's call **without** reserving ownership first must still never
    /// leave the command running with no owner. It is adopted late when the
    /// manager has room, and terminated when it does not — never simply left.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_transport_that_skips_the_reservation_never_leaves_a_command_unowned() {
        use ah_test_process_tree::ProcessTree;

        let mut tree = ProcessTree::new("live_unreserved");
        let directory = tempfile::tempdir().expect("queue dir");
        let store = queue_store(directory.path()).await;

        // With room: adopted late.
        let child = tree
            .spawn(std::process::Command::new("/bin/sh").args(["-c", "exec sleep 100000"]))
            .expect("spawn a command");
        let pid = child.id();
        let (mut live, _queue) = in_band_monitor(
            pid,
            Some(StubTakeover::without_reservation(pid)),
            InteractiveBackgroundSettings::default(),
            &store,
        )
        .await;
        live.started(
            u64::from(pid),
            pid,
            std::process::id(),
            "/bin/sh",
            &args(&["/bin/sh", "-c", "sleep 100000"]),
            StartMarks::default(),
        );
        conclude(&mut live);
        assert_eq!(
            live.background.taken_over_count(),
            1,
            "a released command with no reservation is adopted late rather than abandoned"
        );
        assert!(!pid_terminated(pid), "and it is still running, now owned");
        live.finish().await;
        assert!(eventually_terminated(pid).await, "session end reaps it");

        // The reachable failure: the command is gone by the time the
        // monitor tries to own it (the containment has nothing to attach
        // to). Capacity cannot be the cause — the pre-flight refuses a
        // takeover before the transport is asked, so a manager that is full
        // never releases a call in the first place.
        let dead = tree
            .spawn(std::process::Command::new("/bin/sh").args(["-c", "exit 0"]))
            .expect("spawn a command that ends at once");
        let dead_pid = dead.id();
        assert!(eventually_terminated(dead_pid).await, "it ended");
        let (mut live, queue) = in_band_monitor(
            dead_pid,
            Some(StubTakeover::without_reservation(dead_pid)),
            InteractiveBackgroundSettings::default(),
            &store,
        )
        .await;
        live.started(
            u64::from(dead_pid),
            dead_pid,
            std::process::id(),
            "/bin/sh",
            &args(&["/bin/sh", "-c", "exit 0"]),
            StartMarks::default(),
        );
        conclude(&mut live);
        assert_eq!(
            live.background.taken_over_count(),
            0,
            "nothing is adopted when there is nothing left to own"
        );
        let events = eventually_events(&queue, "org-m11p2", "ses_m11p2_inband", |events| {
            events
                .iter()
                .any(|event| event.kind.as_str() == ah_notification_routing::STALL_CONCLUDED)
        })
        .await;
        assert!(
            events
                .iter()
                .any(|event| event.kind.as_str() == ah_notification_routing::STALL_CONCLUDED),
            "and the conclusion degrades to the queue: {events:#?}"
        );
        live.finish().await;
    }

    /// With the real transport, a command the **agent reported it left running
    /// in the background** is never detached: no tool call waits on it, so its
    /// stall is delivered on the queue and the relay keeps relaying it.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_the_relay_transport_is_not_asked_for_a_backgrounded_command() {
        use ah_notification_routing::STALL_CONCLUDED;

        let mut log = TakeoverLog::new("relay_transport_background");
        let mut tree = ah_test_process_tree::ProcessTree::new("live_relay_background");
        let sockets = tempfile::tempdir().expect("socket dir");
        let transport = Arc::new(
            crate::command_trace_bridge::relay_takeover::RelayTakeover::bind(
                &sockets.path().join("takeover.sock"),
                relay_binary(),
            )
            .expect("bind the takeover socket"),
        );
        let mut child = spawn_relayed(&mut tree, &transport, "exec sleep 100000");
        let pid = awaited_command(&transport, &mut log);

        let directory = tempfile::tempdir().expect("queue dir");
        let store = queue_store(directory.path()).await;
        let (mut live, queue) = in_band_monitor(
            pid,
            Some(transport.clone()),
            InteractiveBackgroundSettings::default(),
            &store,
        )
        .await;
        live.started(
            u64::from(pid),
            pid,
            std::process::id(),
            "/bin/sh",
            &args(&["/bin/sh", "-c", "sleep 100000"]),
            StartMarks::default(),
        );
        // The agent says it left this command running (Gemini CLI's "PID: n").
        live.background_launched(BackgroundLaunch::Pid(pid));
        conclude(&mut live);

        assert_eq!(
            live.background.taken_over_count(),
            0,
            "a backgrounded command is never taken over: {log}"
        );
        assert!(
            !pid_terminated(pid),
            "it keeps running, relayed as before: {log}"
        );
        assert!(
            child.try_wait().ok().flatten().is_none(),
            "nothing was returned to the agent: {log}"
        );
        let events = eventually_events(&queue, "org-m11p2", "ses_m11p2_inband", |events| {
            events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED)
        })
        .await;
        assert!(
            events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED),
            "its stall is delivered on the queue instead: {events:#?} {log}"
        );
        live.finish().await;
        let _ = child.kill();
    }

    /// With the real transport, a takeover the transport cannot complete — the
    /// command is not one of this session's relayed commands — leaves the
    /// agent's call untouched and degrades to the queue.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_real_transport_refusal_leaves_the_call_and_degrades_to_the_queue() {
        use ah_notification_routing::STALL_CONCLUDED;

        let mut log = TakeoverLog::new("relay_transport_refusal");
        let mut tree = ah_test_process_tree::ProcessTree::new("live_relay_refusal");
        let sockets = tempfile::tempdir().expect("socket dir");
        let transport = Arc::new(
            crate::command_trace_bridge::relay_takeover::RelayTakeover::bind(
                &sockets.path().join("takeover.sock"),
                relay_binary(),
            )
            .expect("bind the takeover socket"),
        );
        // A real command of this session, but started without a relay (an
        // image the shim could not load into, a command spawned before the
        // transport was installed): the transport knows nothing about it.
        let child = tree
            .spawn(
                std::process::Command::new("/bin/sh")
                    .args(["-c", "exec sleep 100000"])
                    .stdout(std::process::Stdio::piped()),
            )
            .expect("spawn an unrelayed command");
        let pid = child.id();
        log.line(format!("an unrelayed command: pid {pid}"));
        assert!(
            transport.relayed_commands().is_empty(),
            "no relayed command: {log}"
        );

        let directory = tempfile::tempdir().expect("queue dir");
        let store = queue_store(directory.path()).await;
        let (mut live, queue) = in_band_monitor(
            pid,
            Some(transport.clone()),
            InteractiveBackgroundSettings::default(),
            &store,
        )
        .await;
        live.started(
            u64::from(pid),
            pid,
            std::process::id(),
            "/bin/sh",
            &args(&["/bin/sh", "-c", "sleep 100000"]),
            StartMarks::default(),
        );
        conclude(&mut live);

        assert_eq!(
            live.background.taken_over_count(),
            0,
            "a refused takeover adopts nothing: {log}"
        );
        assert!(!pid_terminated(pid), "the command is untouched: {log}");
        let events = eventually_events(&queue, "org-m11p2", "ses_m11p2_inband", |events| {
            events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED)
        })
        .await;
        assert!(
            events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED),
            "the conclusion degrades to the queue: {events:#?} {log}"
        );
        live.finish().await;
        let _ = child.kill();
    }
}
