// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Implementation of `ah agent record` command
//
// Spawns a command under a PTY, captures output to .ahr file format,
// and provides a basic viewer for monitoring the session.

/// `tokio::select!` for the live loop (RA-M4b): every branch's body starts by
/// telling the relay watchdog the loop is running. The loop is parked while
/// it waits in the select, and an idle loop beats nothing, so a branch that
/// runs long is what the watchdog sees as a stall. One place does it for
/// every branch, so a branch added later cannot forget.
macro_rules! unparked_select {
    ($unpark:expr; $( $pat:pat = $fut:expr $(, if $guard:expr)? => $body:expr $(,)? )*) => {
        tokio::select! {
            $( $pat = $fut $(, if $guard)? => {
                if let Some(unpark) = &$unpark {
                    unpark.unpark();
                }
                $body
            } )*
        }
    };
}

use crate::agent_session_loop::run_session_viewer;
use crate::live_mouse::{AgentMouseTracking, MouseMirror};
use crate::session_viewer_deps::{AgentSessionDependencies, AgentSessionUiMode};
use crate::switchable::{
    ActiveUi, LiveKeyOutcome, LiveMouseOutcome, SwitchableSession, WriterModeSwitch,
};
use crate::terminal::{self, TerminalConfig};
use crate::theme::Theme;
use crate::view::TuiDependencies;
use crate::view_model::agent_session_model::AgentSessionMsg;
use crate::view_model::autocomplete::AutocompleteDependencies;
use crate::view_model::session_viewer_model::{
    SessionViewerMsg, SessionViewerViewModel, switch_to_dashboard_window_sync,
};
use crate::view_model::task_execution::AgentActivityRow;
use crate::viewer::{
    ViewerConfig, build_session_viewer_view_model, launch_task_from_instruction, render_view_frame,
    update_row_metadata_with_autofollow,
};
use ah_agents::request_capture::{self, REQUEST_CAPTURE_ENV, RequestCaptureSetting};
use ah_agents::{
    AgentCommandEvent, AgentCommandsSetup, CommandTraceBridge, CommandTraceBridgeConfig,
};
use ah_core::task_manager::SessionEvent as CoreSessionEvent;
use ah_core::task_manager_ipc::{IpcListener, connect as ipc_connect};
use ah_core::task_manager_wire::{
    SESSION_CONTROL_APPLIED, SESSION_CONTROL_NOT_APPLIED, SESSION_CONTROL_REFUSED,
    SessionControlAckPayload, TaskManagerMessage,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_recorder::{
    AhrWriter, FusionConfig, InMemoryLineIndex, LineIndex, PtyEvent, PtyRecorder,
    PtyRecorderConfig, RecordingSession, TerminalState, WriterConfig,
    apply_recorded_child_logging_defaults,
    format::{
        EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_SESSION_INFO, EVENT_TAG_TOOL_EXECUTION,
        EVENT_TAG_USER_MESSAGE, RecAgentEvent,
    },
};
use ah_rest_api_contract::types::{SessionEvent, SessionToolStatus};
use ah_scenario_format::agent_question::question_agent_from_software;
use ah_server::producer_account_handoff::{PendingHandoff, ProducerAccountHandoff};
use anyhow::{Context, Result};

/// Scan a recorded terminal for file-path links (Session-Viewer-UI-Extensions
/// M5). Builds the workspace filename index at `root` and resolves each
/// in-memory terminal line with the M4 [`ah_recorder::LinkResolver`], producing
/// `SPAN_TERMINAL` [`ah_rest_api_contract::LinkSpan`]s keyed by absolute vt100
/// line index (the same coordinate the viewer renders with). This is
/// executor-side eager resolution — the recorder owns the workspace.
fn scan_recorded_terminal_links(
    state: &std::rc::Rc<std::cell::RefCell<ah_recorder::TerminalState>>,
    root: &std::path::Path,
) -> Vec<ah_rest_api_contract::LinkSpan> {
    let index = match ah_recorder::WorkspaceIndex::build(root) {
        Ok(index) => index,
        Err(_) => return Vec::new(),
    };
    let resolver = ah_recorder::LinkResolver::new(index, None, std::collections::HashSet::new());
    let ts = state.borrow();
    // Absolute indices of the held lines: they start past any lines that
    // dropped off the top of the scrollback.
    let first = ts.first_line_index_in_memory().as_usize();
    let total = ts.total_output_lines_in_memory();
    let mut spans = Vec::new();
    for i in first..first + total {
        if let Some(content) = ts.line_content_by_line_index(ah_recorder::LineIndex(i)) {
            spans.append(&mut resolver.resolve_terminal_line(&content, i as u32, 0));
        }
    }
    spans
}
use clap::Parser;
use crossterm::event::{Event, MouseButton, MouseEventKind};
use ratatui;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::future;
use std::io::{IsTerminal, Write};
use std::mem::ManuallyDrop;
use std::rc::Rc;
use std::sync::Mutex;
// no std::os::fd items needed currently
use std::path::{Path, PathBuf};

use crate::runner_upgrade::UpgradeRunner;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};
use std::thread;
use tokio::io::AsyncWriteExt;
#[cfg(unix)]
use tokio::signal;
use tokio::{
    sync::{broadcast, mpsc},
    time::{Duration, timeout},
};
use tracing::error;
use tracing::{debug, info, trace, warn};

const DEFAULT_RECORDING_TERMINAL_DIMENSIONS: (u16, u16) = (120, 40);

fn parse_nonzero_terminal_dimension(value: &str) -> std::result::Result<u16, String> {
    value
        .parse::<std::num::NonZeroU16>()
        .map(std::num::NonZeroU16::get)
        .map_err(|_| {
            format!("terminal dimension must be an integer greater than zero, got '{value}'")
        })
}

fn detected_recording_terminal_dimensions<E>(
    detected: std::result::Result<(u16, u16), E>,
) -> (u16, u16) {
    ah_recorder::usable_terminal_dimensions(detected)
        .unwrap_or(DEFAULT_RECORDING_TERMINAL_DIMENSIONS)
}

fn explicit_recording_terminal_dimensions(
    cols: Option<u16>,
    rows: Option<u16>,
) -> Result<Option<(u16, u16)>> {
    // Clap rejects zero for CLI callers, but this public execution path is also
    // used programmatically. Validate every supplied axis even when the other
    // one is omitted and the historical behavior is to use detected geometry.
    ah_recorder::validate_terminal_dimensions(cols.unwrap_or(1), rows.unwrap_or(1))
        .context("Invalid explicit terminal dimensions")?;
    Ok(cols.zip(rows))
}

fn validate_runtime_terminal_resize(cols: u16, rows: u16) -> Result<(u16, u16)> {
    ah_recorder::validate_terminal_dimensions(cols, rows).context("Invalid runtime terminal resize")
}

fn validate_runtime_pty_event(event: &PtyEvent) -> Result<()> {
    if let PtyEvent::Resize { cols, rows } = event {
        validate_runtime_terminal_resize(*cols, *rows)?;
    }
    Ok(())
}

/// The ratatui Terminal type used by the headless overlay viewer.
type RatatuiTerminal = ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>;
/// The live viewer's Terminal: it draws into the relay's queued terminal
/// output, never straight to stdout ([`crate::live_relay`]).
type LiveTerminal =
    ratatui::Terminal<ratatui::backend::CrosstermBackend<crate::live_relay::TerminalOutput>>;

static SNAPSHOT_TRACE_LOG_LOCK: Mutex<()> = Mutex::new(());
const NOTIFICATION_SOCKET_CONNECT_RETRIES: usize = 120;
const NOTIFICATION_SOCKET_CONNECT_RETRY_INTERVAL: Duration = Duration::from_millis(250);

/// Bound on the in-memory Agent Activity retain-tail maintained during a
/// recording (Session-Viewer-UI-Extensions M1). The recorder keeps the most
/// recent `ACTIVITY_RETAIN_TAIL_MAX` activity rows for *every* recorded session
/// regardless of the active UI, so the Agent Activity UI can be opened for an
/// already-running session and catch up from this tail (in addition to the
/// durable `events.ahr` catch-up path). Older rows are evicted from the front so
/// the buffer stays bounded on long sessions.
const ACTIVITY_RETAIN_TAIL_MAX: usize = 500;

fn with_snapshot_trace_log_lock<R>(f: impl FnOnce() -> R) -> R {
    let _guard = SNAPSHOT_TRACE_LOG_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    f()
}

fn append_snapshot_trace_line_unlocked(trace_path: Option<&str>, prefix: &str, msg: &str) {
    let Some(path) = trace_path else {
        return;
    };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(format!("[{prefix}] {msg}\n").as_bytes());
    }
}

fn append_snapshot_trace_line(trace_path: Option<&str>, prefix: &str, msg: &str) {
    with_snapshot_trace_log_lock(|| {
        append_snapshot_trace_line_unlocked(trace_path, prefix, msg);
    });
}

#[cfg(test)]
mod snapshot_trace_log_tests {
    use super::{
        NOTIFICATION_SOCKET_CONNECT_RETRIES, NOTIFICATION_SOCKET_CONNECT_RETRY_INTERVAL,
        append_snapshot_trace_line,
    };

    #[test]
    fn notification_socket_connect_budget_covers_slow_child_startup() {
        let budget_ms = NOTIFICATION_SOCKET_CONNECT_RETRY_INTERVAL.as_millis()
            * NOTIFICATION_SOCKET_CONNECT_RETRIES as u128;

        assert!(
            budget_ms >= 30_000,
            "recorder must keep trying long enough for child proxy startup under full-suite load"
        );
    }

    #[test]
    fn snapshot_trace_log_append_serializes_concurrent_writers() {
        let path = std::env::temp_dir().join(format!(
            "ah-snapshot-trace-concurrent-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock before UNIX_EPOCH")
                .as_nanos()
        ));
        let path_string = path.to_string_lossy().into_owned();

        std::thread::scope(|scope| {
            for idx in 0..64 {
                let path = &path_string;
                scope.spawn(move || {
                    append_snapshot_trace_line(
                        Some(path),
                        &format!("expected #{idx:03}"),
                        "TOOL_RESULT tool=tool_result id=copilot-edit-test SKIPPED(copilot_terminal_marker_pending)",
                    );
                });

                let path = &path_string;
                scope.spawn(move || {
                    append_snapshot_trace_line(
                        Some(path),
                        "terminal-marker",
                        "COPILOT_NATIVE_FILE_TOOL line=\"└ Edit test.txt\" ACCEPTED(pending_remaining=0)",
                    );
                });
            }
        });

        let content = std::fs::read_to_string(&path).expect("read trace log");
        let lines: Vec<_> = content.lines().collect();
        assert_eq!(lines.len(), 128, "{content}");
        for line in lines {
            assert!(
                line.starts_with("[expected #") || line.starts_with("[terminal-marker] "),
                "trace line should not contain interleaved prefixes: {line:?}\n{content}"
            );
            assert!(
                line.ends_with(')'),
                "trace line should be complete: {line:?}\n{content}"
            );
        }

        let _ = std::fs::remove_file(path);
    }
}

/// A bundled viewer state: view model, config, and ratatui terminal.
///
/// Used by both the regular session viewer (`viewer_setup`) and the headless overlay
/// (`overlay_viewer`). The terminal is wrapped in `ManuallyDrop` to prevent ratatui's
/// `Terminal::drop()` from running when stdout is closed (tmux pane killed), which would
/// cause a panic via `eprintln!`.
type ViewerBundle = (
    SessionViewerViewModel,
    ViewerConfig,
    ManuallyDrop<RatatuiTerminal>,
);

fn command_is_ah_agent_start(command: &str, args: &[String]) -> bool {
    let program = Path::new(command).file_name().and_then(OsStr::to_str).unwrap_or(command);
    matches!(
        program,
        "ah" | "ah.exe" | "agent-harbor" | "agent-harbor.exe"
    ) && args.first().map(String::as_str) == Some("agent")
        && args.get(1).map(String::as_str) == Some("start")
}

fn agent_start_args_have_request_capture_target(args: &[String]) -> bool {
    let agent = args
        .iter()
        .find_map(|arg| arg.strip_prefix("--agent=").map(|value| value.trim().to_ascii_lowercase()))
        .or_else(|| {
            args.windows(2).find_map(|window| {
                (window[0] == "--agent").then(|| window[1].trim().to_ascii_lowercase())
            })
        });
    matches!(
        agent.as_deref(),
        Some(
            "claude" | "codex" | "cursor" | "cursor-cli" | "gemini" | "opencode" | "qwen" | "goose"
        )
    )
}

/// The `ah` direct launchers whose agent's traffic the transparent request
/// capture wraps (the agents of [`agent_start_args_have_request_capture_target`]).
const CAPTURE_LAUNCHER_SUBCOMMANDS: &[&str] = &[
    "claude",
    "codex",
    "cursor",
    "cursor-cli",
    "gemini",
    "opencode",
    "qwen",
    "goose",
];

/// Whether the recorded command is a direct launcher of such an agent,
/// `ah <agent> ...`: how the REST server's executor and a task manager start a
/// native agent under the recorder (`ah agent record -- ah claude --no-record
/// ...`). The launch runs `ah agent start` in process, whose capture wrapper
/// binds the notification socket the recorder exports as
/// `AH_NOTIFICATION_SOCKET`; without one the captured requests reach no
/// listener and the session gets no `LlmRequest` events
/// (`specs/LLM-Request-Capture.md`; the prompt-cache warmth estimate of
/// `specs/Inbox-Prioritization.md` reads them).
fn command_is_ah_capture_launcher(command: &str, args: &[String]) -> bool {
    let program = Path::new(command).file_name().and_then(OsStr::to_str).unwrap_or(command);
    matches!(
        program,
        "ah" | "ah.exe" | "agent-harbor" | "agent-harbor.exe"
    ) && args
        .first()
        .is_some_and(|subcommand| CAPTURE_LAUNCHER_SUBCOMMANDS.contains(&subcommand.as_str()))
}

/// The recorder's end of the recorded command's LLM request capture
/// (`specs/LLM-Request-Capture.md`).
struct RecorderNotificationEndpoint {
    /// The socket the capture binds and the recorder connects to, exported to
    /// the command as `AH_NOTIFICATION_SOCKET`.
    socket: Option<String>,
    /// The listener a sandboxed capture connects to instead.
    sink: Option<CaptureNotificationSink>,
    /// Own the directories of the endpoints the recorder allocated.
    scopes: Vec<ah_core::task_manager_wire::ScopedSocketPath>,
    /// Why no request capture runs, when that is known before the launch
    /// starts: what the recorder's sources declaration says at start
    /// ([`recorder_sources_declaration`]). `None` when a capture wrapper may
    /// run (it declares), or when an enclosing capture records the traffic.
    uncaptured: Option<UncapturedLaunch>,
    /// The recorded command runs inside an enclosing request capture
    /// (`AH_REQUEST_CAPTURE_ACTIVE`), whose launch declares the traffic it
    /// records: this recorder declares nothing of its own.
    nested: bool,
}

/// Why a recorded launch has no request capture, as its sources declaration
/// states it (`specs/LLM-Traffic-Sources.md` § "The sources declaration").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UncapturedLaunch {
    /// Monitoring is disabled: the recorder's `--no-monitoring`, or the
    /// recorded `ah agent start --no-monitoring`.
    MonitoringDisabled,
    /// Monitoring is on, and request capture is turned off
    /// (`AH_REQUEST_CAPTURE` disabled).
    CaptureNotRequested,
    /// Monitoring is on and capture was not turned off, but no capture
    /// wrapper runs the agent: the command is not a launch one wraps, its
    /// helpers are missing, or the wrapper never attached.
    NoCaptureWrapper,
}

/// The sources declaration the recorder writes for its own launch, or `None`
/// when someone else declares it or nothing is settled yet
/// (`specs/LLM-Traffic-Sources.md` § "The sources declaration").
///
/// A capture wrapper declares the launches it runs: the local capture wrapper
/// `local-mitm` (only it knows whether it records bodies), the device relay
/// `remote-relay`. The recorder declares only what no wrapper can: that
/// nothing records the session's traffic, and why.
///
/// A launch that may be a remote-relay launch (`remote_relay_possible`:
/// [`remote_relay_possible`]) is the relay's to declare whatever happens on
/// this side: a reader applies the last declaration, and the proxy holds the
/// traffic of a relay the recorder cannot see. Only disabled monitoring
/// overrides it, because then the launch records nothing by design.
fn recorder_sources_declaration(
    remote_relay_possible: bool,
    uncaptured: Option<UncapturedLaunch>,
) -> Option<ah_rest_api_contract::llm_traffic_sources::SourcesDeclaration> {
    use ah_rest_api_contract::llm_traffic_sources::{
        CAPTURE_NONE, OFF_CAPTURE_NOT_REQUESTED, OFF_MONITORING_DISABLED, SourcesDeclaration,
    };
    match uncaptured? {
        UncapturedLaunch::MonitoringDisabled => {
            Some(SourcesDeclaration::recording_off(OFF_MONITORING_DISABLED))
        }
        _ if remote_relay_possible => None,
        UncapturedLaunch::CaptureNotRequested => {
            Some(SourcesDeclaration::recording_off(OFF_CAPTURE_NOT_REQUESTED))
        }
        UncapturedLaunch::NoCaptureWrapper => {
            Some(SourcesDeclaration::own_capture(CAPTURE_NONE, false))
        }
    }
}

/// Whether the recorded launch may route its LLM traffic through a device
/// relay to the remote proxy: the launcher said it does (`llm_proxy`, even a
/// value the metadata cannot parse), or it did not resolve the route at all
/// ([`RecordArgs::llm_route_resolved`]).
fn remote_relay_possible(args: &RecordArgs) -> bool {
    args.llm_proxy.is_some() || !args.llm_route_resolved
}

/// The session event of [`recorder_sources_declaration`].
fn recorder_sources_declaration_event(
    session_id: Option<&str>,
    remote_relay_possible: bool,
    uncaptured: Option<UncapturedLaunch>,
) -> Option<SessionEvent> {
    recorder_sources_declaration(remote_relay_possible, uncaptured).map(|declaration| {
        ah_rest_api_contract::llm_traffic_sources::TrafficSourceEvent::Sources(declaration)
            .to_event(session_id, recorder_event_timestamp())
    })
}

/// Whether the recorder sends `event` to its daemon as well as writing it to
/// its recording (`specs/LLM-Traffic-Sources.md` § "To the hub"): the hub
/// receives only what the daemon uploads, so every event it needs to report a
/// session's traffic goes there — the captured `LlmRequest`s, the
/// traffic-source events and the monitoring record. `LlmTraffic` bodies stay
/// in the recording: they are large, and sending them is the fleet recording
/// setting's decision (`specs/LLM-Request-Capture.md`). Judged by kind, so
/// no payload is parsed.
fn sent_to_daemon(event: &SessionEvent) -> bool {
    match event {
        SessionEvent::LlmRequest(_) => true,
        // LRC-AREQ1: the usage record of every request, whichever feed it
        // came from, for the daemon's live consumers and the hub.
        SessionEvent::LlmUsage(_) => true,
        SessionEvent::Orchestration(orchestration) => {
            ah_rest_api_contract::llm_traffic_sources::TrafficSourceEvent::is_traffic_source_kind(
                &orchestration.kind,
            )
        }
        _ => false,
    }
}

/// The session event of one traffic-source record a capture wrapper sent
/// (`ExpectedEventRequest::TrafficSourceRecords`), attributed to this
/// recorder's session; `None`, logged, for anything that is not one of the
/// wrapper kinds (`TrafficSourceEvent::event_from_wire` refuses a forged
/// monitoring record).
fn traffic_source_event_from_wire(
    data: &ah_core::expected_events_client::TrafficSourceRecordsData,
    session_id: Option<&str>,
) -> Option<SessionEvent> {
    let event = ah_rest_api_contract::llm_traffic_sources::TrafficSourceEvent::event_from_wire(
        &data.kind,
        &data.payload,
        session_id,
        recorder_event_timestamp(),
    );
    if event.is_none() {
        // The kind is the sender's: logged bounded (the known kinds are far
        // shorter), never its payload.
        warn!(
            kind = %String::from_utf8_lossy(&data.kind[..data.kind.len().min(64)]),
            bytes = data.payload.len(),
            "Ignoring a traffic-source record of an unknown kind or payload"
        );
    }
    event
}

/// The recorder's notification sink (`specs/LLM-Request-Capture.md` § "The
/// notification sink"): a listener the recorder binds in an endpoint
/// directory of its own session and exports as
/// [`ah_core::expected_events_client::NOTIFICATION_SINK_ENV`]. The Linux local
/// sandbox carries that directory read-only, so a capture running inside it
/// cannot bind a listener there (nor at the notification socket), but it can
/// connect here.
///
/// It takes one connection: the capture connects before it starts the agent,
/// and once the recorder has accepted it the socket is removed, so nothing the
/// agent runs can connect after it and feed the recorder requests of its own.
struct CaptureNotificationSink {
    path: PathBuf,
    listener: ah_ipc::IpcListener,
}

impl CaptureNotificationSink {
    /// Stop accepting: remove the socket so later connections fail.
    fn close(self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The notification endpoint the recorded command's LLM request capture
/// reports on, and the scopes that own what the recorder allocated for it:
/// `--notification-socket`, else an inherited `AH_NOTIFICATION_SOCKET`, else
/// one of its own when the command is a launch the capture wraps and capture
/// is not disabled. Nothing with monitoring off. The recorder exports it to
/// the command as `AH_NOTIFICATION_SOCKET`, where the capture wrapper binds
/// it, and listens on it for the captured requests. With it comes a
/// [`CaptureNotificationSink`], for a capture the sandbox keeps from binding
/// that socket. A recorder nested in another offers its own, which replaces
/// the enclosing one's in the environment of the command it records: the
/// capture that command runs is this recorder's to receive.
fn recorder_notification_socket(args: &RecordArgs) -> Result<RecorderNotificationEndpoint> {
    let mut endpoint = RecorderNotificationEndpoint {
        socket: None,
        sink: None,
        scopes: Vec::new(),
        uncaptured: None,
        nested: request_capture::request_capture_nested(request_capture::process_env),
    };
    if args.no_monitoring {
        endpoint.uncaptured = (!endpoint.nested).then_some(UncapturedLaunch::MonitoringDisabled);
        return Ok(endpoint);
    }
    // Why capture will not run, when the switches already say so, whichever
    // way the socket comes: most specific first, the recorded launch's own
    // monitoring switch, then the capture setting. A wrapper that runs
    // anyway declares after this, and a reader applies the last declaration.
    let switched_off = if agent_start_args_disable_monitoring(&args.args) {
        Some(UncapturedLaunch::MonitoringDisabled)
    } else if RequestCaptureSetting::from_env(request_capture::process_env)
        == RequestCaptureSetting::Disabled
    {
        Some(UncapturedLaunch::CaptureNotRequested)
    } else {
        None
    };
    endpoint.uncaptured = switched_off.filter(|_| !endpoint.nested);
    if let Some(socket) = args
        .notification_socket
        .clone()
        .or_else(|| env::var("AH_NOTIFICATION_SOCKET").ok())
    {
        endpoint.socket = Some(socket);
    } else {
        let capture_wraps_the_command =
            RequestCaptureSetting::from_env(request_capture::process_env)
                != RequestCaptureSetting::Disabled
                && !request_capture::request_capture_nested(request_capture::process_env)
                && ((command_is_ah_agent_start(&args.command, &args.args)
                    && agent_start_args_have_request_capture_target(&args.args))
                    || command_is_ah_capture_launcher(&args.command, &args.args))
                && !agent_start_args_disable_monitoring(&args.args)
                && request_capture_wrapper_prereqs_available();
        if !capture_wraps_the_command {
            // Not switched off and still not wrapped: no wrapper runs, unless
            // an enclosing capture records this traffic (nested), whose
            // launch declares it.
            if switched_off.is_none() && !endpoint.nested {
                endpoint.uncaptured = Some(UncapturedLaunch::NoCaptureWrapper);
            }
            return Ok(endpoint);
        }
        let scope = allocate_scoped_recorder_socket("notify-", "events.sock")
            .context("Failed to allocate notification socket endpoint")?;
        endpoint.socket = Some(scope.path().to_string_lossy().into_owned());
        endpoint.scopes.push(scope);
    }
    // Beside the notification socket when the recorder allocated it (a
    // shorter name than `events.sock`, so within the budget the scope was
    // sized for), else in an endpoint directory of its own.
    let sink_path = match endpoint.scopes.first() {
        Some(scope) => scope.path().parent().map(|dir| dir.join("sink.sock")),
        None => match allocate_scoped_recorder_socket("sink-", "sink.sock") {
            Ok(scope) => {
                let path = scope.path().to_path_buf();
                endpoint.scopes.push(scope);
                Some(path)
            }
            Err(error) => {
                warn!(%error, "Failed to allocate the request-capture notification sink");
                None
            }
        },
    };
    endpoint.sink = sink_path.and_then(|path| {
        match ah_ipc::IpcListener::bind_owner_only(&path) {
            Ok(listener) => Some(CaptureNotificationSink { path, listener }),
            Err(error) => {
                // A sandboxed capture then cannot reach the recorder, and the
                // session reports the degraded capture; nothing else changes.
                warn!(%error, "Failed to bind the request-capture notification sink");
                None
            }
        }
    });
    Ok(endpoint)
}

/// Attach to the recorded command's request capture: connect to the
/// notification socket it binds, or accept the connection it makes to the
/// recorder's sink when it runs in a sandbox, whichever happens first, for as
/// long as the connect budget lasts or until `stopped` says to give up. The
/// sink is closed either way: a capture that attached through the socket
/// leaves it nothing to accept.
async fn attach_to_request_capture(
    socket_path: &str,
    mut sink: Option<CaptureNotificationSink>,
    stopped: impl Fn() -> bool,
) -> Option<ah_core::expected_events_client::ExpectedEventsClient> {
    use ah_core::expected_events_client::ExpectedEventsClient;
    let attached = 'attach: {
        for attempt in 0..NOTIFICATION_SOCKET_CONNECT_RETRIES {
            if stopped() {
                break 'attach None;
            }
            match ExpectedEventsClient::connect(Path::new(socket_path)).await {
                Ok(client) => {
                    info!(%socket_path, attempt, "Connected to LLM proxy notification socket");
                    break 'attach Some(client);
                }
                Err(error) if attempt + 1 == NOTIFICATION_SOCKET_CONNECT_RETRIES => {
                    // No capture proxy bound it: the launch runs uncaptured.
                    debug!(%error, "No LLM proxy on the notification socket");
                }
                Err(_) => {}
            }
            let wait = tokio::time::sleep(NOTIFICATION_SOCKET_CONNECT_RETRY_INTERVAL);
            let Some(open) = sink.as_mut() else {
                wait.await;
                continue;
            };
            let accepted = tokio::select! {
                accepted = open.listener.accept() => accepted,
                _ = wait => continue,
            };
            match accepted {
                Ok(stream) => {
                    info!(
                        sink = %open.path.display(),
                        attempt,
                        "LLM proxy connected to the notification sink"
                    );
                    break 'attach Some(ExpectedEventsClient::from_stream(stream));
                }
                Err(error) => {
                    warn!(%error, "Failed to accept on the notification sink");
                    if let Some(failed) = sink.take() {
                        failed.close();
                    }
                }
            }
        }
        None
    };
    if let Some(sink) = sink {
        sink.close();
    }
    attached
}

/// How long [`forward_captured_llm_requests`] keeps reading the notification
/// socket once the recorder has stopped its producers: the requests the
/// capture wrote before the agent exited are already buffered and arrive at
/// once, so the drain ends after the socket has been quiet this long (or the
/// capture closes it).
const CAPTURED_REQUEST_DRAIN_IDLE: Duration = Duration::from_millis(200);

/// Forward the captured LLM requests the capture reports on `socket_path` as
/// `LlmRequest` session events of `session_id`, into the passthrough
/// recording and the session's event sink (the REST task-manager socket),
/// until the recorder stops its producers (`stop`). The requests still
/// buffered on the socket when it does are forwarded before this returns:
/// the last request of a turn is the prompt-cache warmth anchor
/// (`specs/Inbox-Prioritization.md` § "Anchor"), so losing it would date the
/// session's cache by an earlier request. The foreground recorder does the
/// same in its notification listener.
///
/// The capture's traffic-source records (`specs/LLM-Traffic-Sources.md`) go
/// the same way. When no capture ever attaches, `never_attached` (the
/// recorder's own sources declaration, [`recorder_sources_declaration`]) is
/// recorded and sent instead.
///
/// Each call's usage record (`specs/LLM-Request-Capture.md` LRC-AREQ1) goes
/// to `usage`, the passthrough recorder's live usage feed
/// ([`run_passthrough_usage_feed`]), which counts each provider request once
/// before it reaches the recording and the session.
#[allow(clippy::too_many_arguments)]
async fn forward_captured_llm_requests(
    socket_path: String,
    capture_sink: Option<CaptureNotificationSink>,
    session_id: Option<String>,
    feed: PassthroughFeed,
    sink: Option<mpsc::Sender<SessionEvent>>,
    usage: mpsc::UnboundedSender<PassthroughUsageInput>,
    stop: Arc<AtomicBool>,
    attached_capability: Option<SessionEvent>,
    never_attached: Option<SessionEvent>,
) {
    let Some(client) =
        attach_to_request_capture(&socket_path, capture_sink, || stop.load(Ordering::SeqCst)).await
    else {
        if let Some(event) = never_attached {
            let tag = ah_recorder::format::session_event_kind_tag(&event);
            if let Err(error) =
                forward_passthrough_session_event(&feed, sink.as_ref(), event, tag).await
            {
                warn!(%error, "Failed to record the uncaptured launch's sources declaration");
            }
        }
        return;
    };
    // OpenTelemetry (M3): tell the capture which `ah.turn` is current, now
    // and whenever a turn opens, on this same connection — as the foreground
    // recorder's notification listener does.
    if let Some(telemetry) = feed.telemetry.as_ref() {
        tokio::spawn(ah_recorder::telemetry::deliver_turns(
            telemetry.subscribe_turns(),
            client.responder(),
        ));
    }
    // The start profile could not claim a capture nobody had seen yet; now
    // one is attached, and the last capability event in the recording is the
    // authoritative one. The daemon gets it too, for the hub.
    if let Some(event) = attached_capability {
        let tag = ah_recorder::format::session_event_kind_tag(&event);
        if let Err(error) =
            forward_passthrough_session_event(&feed, sink.as_ref(), event, tag).await
        {
            warn!(%error, "Failed to record the attached request-capture capability");
        }
    }
    // One read is in flight at a time, and it survives the ticks that poll
    // `stop`: `recv_request` is not cancel-safe (dropping it part-way through
    // a frame loses the bytes it consumed and desynchronises the
    // length-prefixed stream), so the read owns the client and hands it back
    // with what it read.
    let mut pending = Box::pin(read_captured_request(client));
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        if stop.load(Ordering::SeqCst) {
            // Drain what the capture already wrote, as the anti-halting
            // forwarder drains its channel, before the session's terminal
            // status follows.
            while let Ok((client, request)) =
                tokio::time::timeout(CAPTURED_REQUEST_DRAIN_IDLE, &mut pending).await
            {
                if forward_captured_request(
                    request,
                    session_id.as_deref(),
                    &feed,
                    sink.as_ref(),
                    &usage,
                )
                .await
                .is_break()
                {
                    return;
                }
                pending.set(read_captured_request(client));
            }
            return;
        }
        tokio::select! {
            (client, request) = &mut pending => {
                if forward_captured_request(
                    request,
                    session_id.as_deref(),
                    &feed,
                    sink.as_ref(),
                    &usage,
                )
                .await
                .is_break()
                {
                    return;
                }
                pending.set(read_captured_request(client));
            }
            // Wakes the loop to look at `stop`.
            _ = tick.tick() => {}
        }
    }
}

/// The next request on the notification socket, with the client that read it.
async fn read_captured_request(
    mut client: ah_core::expected_events_client::ExpectedEventsClient,
) -> (
    ah_core::expected_events_client::ExpectedEventsClient,
    Result<
        ah_core::expected_events_client::ExpectedEventRequest,
        ah_core::expected_events_client::ExpectedEventsClientError,
    >,
) {
    let request = client.recv_request().await;
    (client, request)
}

/// Forward one read of [`forward_captured_llm_requests`]; `Break` when the
/// socket or the event feed is gone and forwarding ends.
async fn forward_captured_request(
    request: Result<
        ah_core::expected_events_client::ExpectedEventRequest,
        ah_core::expected_events_client::ExpectedEventsClientError,
    >,
    session_id: Option<&str>,
    feed: &PassthroughFeed,
    sink: Option<&mpsc::Sender<SessionEvent>>,
    usage: &mpsc::UnboundedSender<PassthroughUsageInput>,
) -> std::ops::ControlFlow<()> {
    use ah_core::expected_events_client::{
        ExpectedEventRequest as Request, ExpectedEventsClientError,
    };
    use std::ops::ControlFlow;
    let (event, what) = match request {
        Ok(Request::LlmApiCall(data)) => {
            // LRC-AREQ1: the call's usage record goes through the live usage
            // feed, which writes it beside this `LlmRequest` unless another
            // feed already counted the request.
            if let SessionEvent::LlmUsage(record) = usage_event_from_llm_api_call(&data, session_id)
            {
                // A closed feed has ended with the session: nothing to count.
                let _ = usage.send(PassthroughUsageInput::Proxy(record));
            }
            (
                session_event_from_llm_api_call(data, session_id),
                "a captured LLM request",
            )
        }
        // `specs/LLM-Traffic-Sources.md`: a wrapper's declaration and the
        // relay's records, for the recording and the daemon.
        Ok(Request::TrafficSourceRecords(data)) => {
            match traffic_source_event_from_wire(&data, session_id) {
                Some(event) => {
                    // NI-AREQ3: the remote proxy's records of login refusals
                    // it passed on, for the state feed's next tick.
                    for at_ms in login_rejections_of(&event) {
                        feed.note_login_rejected(at_ms);
                    }
                    (event, "a traffic-source record")
                }
                None => return ControlFlow::Continue(()),
            }
        }
        // An overload the capture absorbed: the prevented halt the foreground
        // recorder records too (`specs/Prevented-Halts-Metric.md`), counted
        // in `ah.anti_halting.recoveries`.
        Ok(Request::RateLimitAbsorbed(data)) => {
            // The hold, then its reason when the capture sent one
            // (Session-Analytics M7 D2).
            for event in session_events_from_rate_limit_absorbed(&data) {
                let tag = ah_recorder::format::session_event_kind_tag(&event);
                if let Err(error) = forward_passthrough_session_event(feed, sink, event, tag).await
                {
                    warn!(%error, "Failed to record an absorbed provider overload");
                    return ControlFlow::Break(());
                }
            }
            return ControlFlow::Continue(());
        }
        // HD-AREQ6: a hand-off the proxy delivered, or the answer that ended
        // its held sequence; `forward_passthrough_session_event` opens the
        // overload-resume episode when the turn then ends.
        Ok(Request::OverloadHold(data)) => (
            session_event_from_overload_hold(&data),
            "an overload hand-off",
        ),
        // NI-AREQ3: the proxy passed the provider's refusal of the agent's
        // login on; the state feed's next tick applies it to the activity.
        Ok(Request::LoginRejected(data)) => {
            let event = session_event_from_login_rejected(&data);
            if let Some(at_ms) = login_rejected_at(&event) {
                feed.note_login_rejected(at_ms);
            }
            (event, "a login refusal")
        }
        // Expected tool events and the rest belong to the snapshot
        // machinery, which the passthrough recorder does not run.
        Ok(_) => return ControlFlow::Continue(()),
        Err(ExpectedEventsClientError::ConnectionClosed) => return ControlFlow::Break(()),
        Err(error) => {
            warn!(%error, "Error receiving from the notification socket");
            return ControlFlow::Break(());
        }
    };
    let tag = ah_recorder::format::session_event_kind_tag(&event);
    if let Err(error) = forward_passthrough_session_event(feed, sink, event, tag).await {
        warn!(%error, "Failed to record {what}");
        return ControlFlow::Break(());
    }
    ControlFlow::Continue(())
}

fn agent_start_args_disable_monitoring(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--no-monitoring")
}

fn executable_available(name: &str, env_keys: &[&str]) -> bool {
    for key in env_keys {
        if let Some(path) = env::var_os(key).map(PathBuf::from) {
            if path.is_file() {
                return true;
            }
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join(name).is_file() {
                return true;
            }
        }
    }
    env::var_os("PATH")
        .map(|path| env::split_paths(&path).any(|dir| dir.join(name).is_file()))
        .unwrap_or(false)
}

fn node_connect_shim_available() -> bool {
    for key in ["AH_NODE_CONNECT_SHIM_PATH", "AH_MITM_NODE_CONNECT_SHIM"] {
        if let Some(path) = env::var_os(key).map(PathBuf::from) {
            if path.is_file() {
                return true;
            }
        }
    }
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        if Path::new(manifest_dir)
            .join("..")
            .join("..")
            .join("scripts")
            .join("ah_node_connect_redirect.cjs")
            .is_file()
        {
            return true;
        }
    }
    false
}

fn request_capture_wrapper_prereqs_available() -> bool {
    executable_available(
        if cfg!(windows) {
            "llm-api-proxy.exe"
        } else {
            "llm-api-proxy"
        },
        &["AH_LLM_API_PROXY_BIN", "LLM_API_PROXY"],
    ) && (find_command_trace_shim_lib().is_some() || node_connect_shim_available())
}

fn monitoring_capabilities_value(
    no_monitoring: bool,
    has_notification_socket: bool,
    secret_shielding: SecretShieldingPosture,
    session_watcher_active: bool,
) -> serde_json::Value {
    if no_monitoring {
        serde_json::json!({
            "enabled": false,
            "transport": "none",
            "llm_request_capture": false,
            "token_usage_source": "none",
            "tool_boundary_source": "session-file-if-available",
            "snapshot_indicators": false,
            "event_fusion": "session-files-only",
            "notification_socket": false,
            // Shielding depends on the proxy being in path; disabled monitoring
            // is always `off`.
            "secret_shielding": SecretShieldingPosture::Off.as_str(),
        })
    } else {
        // FM1: event fusion is "full" when the recorder is feeding a real event
        // source into its EventFusionBuffer — either the LLM proxy notification
        // socket OR the per-agent native session-file watcher (which now runs
        // inside `ah agent record` and routes parsed SessionEvents through the
        // fusion buffer). Without either source there is nothing to fuse, so the
        // profile stays "degraded".
        let event_fusion_full = has_notification_socket || session_watcher_active;
        serde_json::json!({
            "enabled": true,
            "transport": if has_notification_socket { "transparent-mitm-or-proxy" } else { "command-trace/session-hooks" },
            "llm_request_capture": has_notification_socket,
            "token_usage_source": if has_notification_socket { "provider-response" } else { "session-file-if-available" },
            "tool_boundary_source": if has_notification_socket { "llm-proxy+session-file" } else { "session-file-or-command-trace" },
            "snapshot_indicators": true,
            "event_fusion": if event_fusion_full { "full" } else { "degraded" },
            "notification_socket": has_notification_socket,
            "secret_shielding": secret_shielding.as_str(),
        })
    }
}

/// The `SessionEvent::Orchestration` carrying the monitoring-capabilities
/// profile, written to the AHR as an `EVENT_TAG_SESSION_INFO` `RecAgentEvent`
/// and sent to the daemon, by the foreground path
/// ([`write_monitoring_capabilities_event`]) and the headless passthrough path.
fn monitoring_capabilities_session_event(
    session_id: Option<&str>,
    no_monitoring: bool,
    has_notification_socket: bool,
    secret_shielding: SecretShieldingPosture,
    session_watcher_active: bool,
) -> SessionEvent {
    let payload = serde_json::json!({
        "monitoring": monitoring_capabilities_value(
            no_monitoring,
            has_notification_socket,
            secret_shielding,
            session_watcher_active,
        ),
    });
    SessionEvent::Orchestration(ah_rest_api_contract::types::SessionOrchestrationEvent {
        kind: b"monitoring_capabilities".to_vec(),
        target_session_id: session_id.map(|id| id.as_bytes().to_vec()),
        description: Some(b"Agent Harbor monitoring capability profile".to_vec()),
        // A `json!` value always serializes.
        payload: Some(payload.to_string().into_bytes()),
        timestamp: recorder_event_timestamp(),
    })
}

/// Write the monitoring capability record to the AHR and send it to the
/// daemon, which the hub receives it from (`specs/LLM-Traffic-Sources.md`
/// § "To the hub": a hub without it cannot tell an uncaptured session from
/// one whose capture it has not received).
#[allow(clippy::too_many_arguments)]
fn write_monitoring_capabilities_event(
    session: &RecordingSession,
    daemon: &mut impl SessionEventSink,
    session_id: Option<&str>,
    no_monitoring: bool,
    has_notification_socket: bool,
    secret_shielding: SecretShieldingPosture,
    session_watcher_active: bool,
) -> Result<()> {
    record_session_info_event(
        session,
        daemon,
        monitoring_capabilities_session_event(
            session_id,
            no_monitoring,
            has_notification_socket,
            secret_shielding,
            session_watcher_active,
        ),
    )
}

/// Write `event`, a fact about the session's setup, to the AHR as an
/// `EVENT_TAG_SESSION_INFO` record, and send it to the daemon. Each copy is
/// independent of the other: the daemon is sent the event even when the AHR
/// write fails, whose error is returned.
fn record_session_info_event(
    session: &RecordingSession,
    daemon: &mut impl SessionEventSink,
    event: SessionEvent,
) -> Result<()> {
    let written = serde_json::to_vec(&event).map_err(anyhow::Error::from).and_then(|payload| {
        session.append_record(ah_recorder::Record::AgentEvent(RecAgentEvent::new(
            ah_recorder::now_ns(),
            0,
            EVENT_TAG_SESSION_INFO,
            payload,
        )))
    });
    daemon.deliver(event);
    written
}

/// The timestamp the recorder stamps on every event it sends the daemon:
/// Unix **milliseconds**, the unit the daemon's own events use.
///
/// The daemon reads a value below 10^10 as seconds (`event_timestamp_to_datetime`
/// in `ah-rest-server`), so a seconds stamp is not misread, but it is floored
/// to the whole second, and a session's start is the earliest of its events.
/// The recorder used to send seconds, so every recorded session reported a
/// `started_at` up to a second earlier than it began, and two sessions could
/// not be ordered against each other's start and end at all within a second.
fn recorder_event_timestamp() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default()
}

/// The lifecycle status event the recorder sends the daemon, stamped now.
fn recorder_status_event(status: ah_domain_types::TaskState) -> SessionEvent {
    SessionEvent::status(status.into(), recorder_event_timestamp())
}

/// The `session_metadata` event the recorder writes at the start of a
/// recording (an `EVENT_TAG_SESSION_INFO` record) and sends the daemon: the
/// agent the launch names (`agent.agent.software`, and the launcher's probed
/// `agent.agent.version`, `latest` without one), its model and its workspace.
/// `None` when the launch names no agent. Public so a test can write the
/// record exactly as the recorder does; the `.ahr` replay viewer's version
/// popup reads it back (`crate::replay::recorded_agent`).
pub fn session_metadata_event(args: &RecordArgs) -> Option<SessionEvent> {
    let software = args
        .agent_software
        .as_deref()
        .and_then(|value| value.parse::<AgentSoftware>().ok())?;
    let model = args
        .agent_model
        .as_ref()
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| "default".to_string());
    // The detected version when the launcher has one; `latest` (a stand-in,
    // `ah_rest_api_contract::reported_agent_detail`) otherwise.
    let version = args
        .agent_version
        .as_deref()
        .map(str::trim)
        .filter(|version| !version.is_empty())
        .unwrap_or("latest")
        .to_string();
    let agent = AgentChoice {
        agent: AgentSoftwareBuild { software, version },
        model,
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    };
    // Include the launcher's working directory (set via `--cwd`) so the REST
    // session view can show where the session is actually operating, instead
    // of falling back to the `/tmp/workspace` placeholder. Bug C in the
    // 2026-05-30 platform security campaign findings. `args.repo` is the
    // cwd string the launcher built from `CommonAgentFlags::cwd`.
    let mut payload = serde_json::json!({ "agent": agent });
    if let Some(workspace) = args.repo.as_ref().filter(|s| !s.trim().is_empty()) {
        payload["workspace_path"] = serde_json::json!(workspace);
    }
    if let Some(task_prompt) = args.task_prompt.as_ref().map(|s| s.trim()).filter(|s| !s.is_empty())
    {
        payload["task_prompt"] = serde_json::json!(task_prompt);
    }
    if let Some(workspace_provider) =
        args.workspace_provider.as_ref().map(|s| s.trim()).filter(|s| !s.is_empty())
    {
        payload["workspace_provider"] = serde_json::json!(workspace_provider);
    }
    if let Some(fs_snapshots) =
        args.fs_snapshots.as_ref().map(|s| s.trim()).filter(|s| !s.is_empty())
    {
        payload["fs_snapshots"] = serde_json::json!(fs_snapshots);
    }
    if let Some(remote_starting_point) =
        args.remote_starting_point.as_ref().map(|s| s.trim()).filter(|s| !s.is_empty())
    {
        match serde_json::from_str::<serde_json::Value>(remote_starting_point) {
            Ok(value) if value.is_object() => {
                payload["remote_starting_point"] = value;
            }
            Ok(value) => {
                warn!(
                    kind = ?value,
                    "Ignoring remote starting-point recorder metadata because it is not a JSON object"
                );
            }
            Err(error) => {
                warn!(
                    %error,
                    "Ignoring invalid remote starting-point recorder metadata"
                );
            }
        }
    }
    // Remote LLM proxy (decision Q15): the proxy's origin and the capture
    // session its log files this session's requests under.
    if let Some(llm_proxy) = args.llm_proxy.as_deref().and_then(RecordedLlmProxy::parse) {
        payload["llm_proxy"] = serde_json::json!({
            "url": llm_proxy.url,
            "capture_session_id": llm_proxy.capture_session_id,
        });
    }
    Some(SessionEvent::Orchestration(
        ah_rest_api_contract::types::SessionOrchestrationEvent {
            kind: b"session_metadata".to_vec(),
            target_session_id: args.session_id.as_ref().map(|id| id.as_bytes().to_vec()),
            description: Some(b"Agent Harbor foreground session metadata".to_vec()),
            payload: serde_json::to_vec(&payload).ok(),
            timestamp: recorder_event_timestamp(),
        },
    ))
}

fn write_session_metadata_event(session: &RecordingSession, args: &RecordArgs) -> Result<()> {
    if let Some(event) = session_metadata_event(args) {
        write_session_event_record(session, &event, 0, EVENT_TAG_SESSION_INFO)?;
    }
    Ok(())
}

/// What reads the model a native session's transcript reports, for a launch
/// that named none: only a Claude Code session's has one
/// ([`ah_agents::ClaudeReportedModel`]). A launch that named its model keeps
/// it; the `default` stand-in names none.
fn agent_reported_model_reader(
    launch_model: Option<&str>,
    agent: Option<&ah_core::observed_events::AgentType>,
) -> Option<ah_agents::ClaudeReportedModel> {
    let launch_named_one =
        launch_model.and_then(ah_rest_api_contract::reported_agent_detail).is_some();
    (!launch_named_one && agent == Some(&ah_core::observed_events::AgentType::ClaudeCode))
        .then(ah_agents::ClaudeReportedModel::default)
}

/// The `model_selected` event (the one ACP sessions emit for an acknowledged
/// selection) for the model a native session's transcript reports. The
/// daemon keeps it as the session's model and registers the session again
/// with the servers it is owed to (`specs/Auto-Daemonization.md` § AHR
/// streaming upstream, step 0). It is stamped when the watcher read the
/// transcript record, as that record's activity events are
/// (`fusion_feed_from_session_file_event`): a later stamp would place the
/// model after its own turn's activity, which a warmth estimate reads as a
/// switch of model while the session waits.
fn agent_reported_model_event(
    session_id: Option<&str>,
    model: &str,
    detected_at: chrono::DateTime<chrono::Utc>,
) -> SessionEvent {
    SessionEvent::orchestration(
        "model_selected".to_owned(),
        session_id.map(str::to_owned),
        Some("Agent reported its model in its session transcript".to_owned()),
        Some(serde_json::json!({ "model": model }).to_string()),
        u64::try_from(detected_at.timestamp_millis()).unwrap_or_default(),
    )
}

// ── FM1: Recorder → EventFusionBuffer session-event wiring ─────────────────────
//
// `ah agent record` owns the recorded agent's PTY child, so it is the correct
// place to run the agent's native session-file watcher and feed the parsed
// SessionEvents into the recorder's EventFusionBuffer (per
// specs/AHR-Event-Fusion.md, source #4). Without this the AHR carried
// only PTY RecData + shim RecSnapshots + tag-5 SESSION_INFO metadata and never
// any tool/thought/message RecAgentEvents.

/// Map the recorder's `--agent-software` value onto the [`AgentType`] used by the
/// native session-file watchers: the canonical conversion
/// (`AgentType::from_software`), for the agents that have a watcher. Muse and
/// the Cursor store have none yet, so they get no watcher.
fn agent_software_to_watcher_agent_type(
    software: AgentSoftware,
) -> Option<ah_core::observed_events::AgentType> {
    use ah_core::observed_events::AgentType;
    AgentType::from_software(software)
        .filter(|agent_type| !matches!(agent_type, AgentType::Muse | AgentType::Cursor))
}

fn remote_command_exec_socket() -> Option<std::ffi::OsString> {
    std::env::var_os("AH_REMOTE_COMMAND_EXEC_SOCKET").filter(|value| !value.is_empty())
}

fn expected_native_session_workspace(repo: Option<&str>) -> Result<PathBuf> {
    repo.map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(std::env::current_dir)
        .context("resolve expected native-session workspace")
}

/// The environment the native session-file watcher derives its watch roots
/// from: the recorded child's own environment, plus the home the launcher
/// resolved for the agent (`RecordArgs::agent_home`) when the child's
/// environment does not name one.
///
/// A host-home launch (`ah claude --home-isolation host`, the
/// `ai --ah-lite` composition) leaves `HOME` out of the child's environment
/// because the agent inherits the caller's own. The watcher cannot see that
/// inheritance, so without the launcher's resolved home it fell back to the
/// AH-managed home, where such an agent writes nothing, and the session's
/// transcript content never reached the event store.
use crate::record_native_sessions::{
    launch_fork_of, listing_recorded_native_sessions, prepare_native_session_lease,
};

fn watcher_env_with_agent_home(
    env: &[(String, String)],
    agent_home: Option<&str>,
) -> Vec<(String, String)> {
    let mut env = env.to_vec();
    let names_home = env
        .iter()
        .any(|(key, value)| (key == "HOME" || key == "USERPROFILE") && !value.trim().is_empty());
    if let Some(home) = agent_home.filter(|home| !home.trim().is_empty()).filter(|_| !names_home) {
        env.push(("HOME".to_owned(), home.to_owned()));
    }
    env
}

/// Lower one watcher-parsed [`SessionFileEvent`] into the durable contract
/// [`SessionEvent`] the recorder persists as a `RecAgentEvent` payload, plus the
/// fusion routing metadata (`event_kind_tag`, correlation `tool_use_id`, and
/// whether the event `expects_snapshot`). The content is entirely the watcher's
/// parse of the real agent session file — a semantic lowering, not fabrication.
///
/// This is the full-payload AHR projection. The independent
/// [`ah_agents::NativeSessionApiProjector`] projection keeps the
/// REST/WebUI payload bounded, while this routine also supplies the fusion
/// metadata [`EventFusionBuffer`] needs for correlation.
fn fusion_feed_from_session_file_event(
    ev: &ah_agents::SessionFileEvent,
    tool_names: &mut HashMap<String, String>,
) -> Option<(SessionEvent, u8, Option<String>, bool)> {
    use ah_agents::SessionEntryType;
    let ts = ev.detected_at.timestamp_millis() as u64;
    match &ev.entry_type {
        SessionEntryType::UserMessage { content } => Some((
            SessionEvent::user_input(
                content.clone(),
                "text",
                None,
                Some("native-session".into()),
                ts,
            ),
            EVENT_TAG_USER_MESSAGE,
            None,
            false,
        )),
        SessionEntryType::AgentMessage {
            content,
            is_thinking,
        } => {
            if content.trim().is_empty() {
                return None;
            }
            let reasoning = is_thinking.then(|| "session-file:thinking".to_string());
            Some((
                SessionEvent::thought(content.clone(), reasoning, ts),
                EVENT_TAG_AGENT_MESSAGE,
                None,
                false,
            ))
        }
        SessionEntryType::ToolUse {
            tool_name,
            tool_id,
            args,
        } => {
            let id = tool_id.clone().unwrap_or_else(|| ev.event_id.clone());
            tool_names.insert(id.clone(), tool_name.clone());
            Some((
                SessionEvent::tool_use(
                    tool_name.clone(),
                    args.to_string(),
                    id.clone(),
                    SessionToolStatus::Started,
                    ts,
                ),
                EVENT_TAG_TOOL_EXECUTION,
                // A ToolUse expects a filesystem snapshot: buffer it in the
                // fusion layer keyed on tool_use_id so a shim/hook snapshot for
                // the same id correlates. If no snapshot arrives it is flushed
                // uncorrelated on timeout / at session end.
                Some(id),
                true,
            ))
        }
        SessionEntryType::ToolResult {
            tool_id,
            content,
            is_error,
        } => {
            let tool_name = tool_names.get(tool_id).cloned().unwrap_or_else(|| "Bash".to_string());
            let status = if *is_error {
                SessionToolStatus::Failed
            } else {
                SessionToolStatus::Completed
            };
            Some((
                SessionEvent::tool_result(tool_name, content.clone(), tool_id.clone(), status, ts),
                EVENT_TAG_TOOL_EXECUTION,
                Some(tool_id.clone()),
                false,
            ))
        }
        SessionEntryType::SessionHeader { .. } | SessionEntryType::Unknown { .. } => None,
    }
}

fn should_forward_native_event_to_api(
    agent: &ah_core::observed_events::AgentType,
    event: &ah_agents::SessionFileEvent,
    seen_codex_user_messages: &mut HashSet<String>,
) -> bool {
    if *agent != ah_core::observed_events::AgentType::Codex {
        return true;
    }
    let ah_agents::SessionEntryType::UserMessage { content } = &event.entry_type else {
        return true;
    };
    seen_codex_user_messages.insert(content.clone())
}

fn native_session_entry_kind(entry: &ah_agents::SessionEntryType) -> &'static str {
    match entry {
        ah_agents::SessionEntryType::SessionHeader { .. } => "session_header",
        ah_agents::SessionEntryType::UserMessage { .. } => "user_message",
        ah_agents::SessionEntryType::AgentMessage { .. } => "agent_message",
        ah_agents::SessionEntryType::ToolUse { .. } => "tool_use",
        ah_agents::SessionEntryType::ToolResult { .. } => "tool_result",
        ah_agents::SessionEntryType::Unknown { .. } => "unknown",
    }
}

#[cfg(test)]
mod native_event_projection_tests;

/// Feed one watcher-parsed session-file event into the recorder's
/// [`EventFusionBuffer`] (via [`RecordingSession::feed_session_event`]), so the
/// AHR gains correlated `RecSnapshot` + `RecAgentEvent` records.
fn feed_session_file_event_into_fusion(
    session: &mut RecordingSession,
    tool_names: &mut HashMap<String, String>,
    ev: &ah_agents::SessionFileEvent,
) {
    let Some((event, tag, tool_use_id, expects_snapshot)) =
        fusion_feed_from_session_file_event(ev, tool_names)
    else {
        return;
    };
    let payload = match serde_json::to_vec(&event) {
        Ok(p) => p,
        Err(error) => {
            warn!(%error, "Failed to serialize native session event for fusion");
            return;
        }
    };
    if let Err(error) =
        session.feed_session_event(tool_use_id.as_deref(), tag, payload, expects_snapshot)
    {
        warn!(%error, "Failed to feed native session event into fusion buffer");
    }
}

/// Codex preambles and silent reasoning are not turn boundaries. Only a native
/// task_complete record is sufficient evidence to report awaiting input.
#[derive(Default)]
struct NativeTurnSettle {
    pending_tools: std::collections::HashSet<String>,
    candidate: Option<std::time::Instant>,
    awaiting: bool,
}

impl NativeTurnSettle {
    fn observe(
        &mut self,
        event: &ah_agents::SessionFileEvent,
        now: std::time::Instant,
    ) -> Option<SessionEvent> {
        use ah_agents::session_watchers::SessionEntryType;
        match &event.entry_type {
            SessionEntryType::AgentMessage {
                is_thinking: false,
                content,
            } if !content.trim().is_empty() => {
                self.candidate = None;
            }
            SessionEntryType::ToolUse { tool_id, .. } => {
                if let Some(tool_id) = tool_id {
                    self.pending_tools.insert(tool_id.clone());
                }
                self.candidate = None;
            }
            SessionEntryType::ToolResult { tool_id, .. } => {
                self.pending_tools.remove(tool_id);
                self.candidate = None;
            }
            SessionEntryType::UserMessage { .. } | SessionEntryType::AgentMessage { .. } => {
                self.candidate = None;
            }
            SessionEntryType::Unknown { .. }
                if event
                    .raw_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                    .is_some_and(|value| {
                        value.pointer("/payload/type").and_then(serde_json::Value::as_str)
                            == Some("task_complete")
                    }) =>
            {
                self.pending_tools.clear();
                self.candidate = Some(now);
                return None;
            }
            _ => return None,
        }
        if std::mem::take(&mut self.awaiting) {
            let deliverer = if matches!(&event.entry_type, SessionEntryType::UserMessage { .. }) {
                ah_rest_api_contract::SessionDeliverer::Human
            } else {
                ah_rest_api_contract::SessionDeliverer::System
            };
            return Some(SessionEvent::session_resumed(
                deliverer,
                chrono::Utc::now().timestamp_millis() as u64,
            ));
        }
        None
    }

    /// When the candidate turn end settles, if one is being timed.
    fn deadline(&self) -> Option<std::time::Instant> {
        self.candidate
    }

    fn settled(&mut self, now: std::time::Instant) -> Option<Vec<SessionEvent>> {
        if self.candidate.is_some_and(|candidate| now >= candidate) {
            self.candidate = None;
            self.awaiting = true;
            Some(SessionEvent::awaiting_input_pair(
                "codex-task-complete",
                ah_rest_api_contract::AwaitingInputKind::TurnEnded,
                chrono::Utc::now().timestamp_millis() as u64,
            ))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod native_turn_settle_tests {
    use super::*;
    use ah_agents::{SessionEntryType, SessionFileEvent};

    #[test]
    fn codex_settle_requires_assistant_output_and_no_outstanding_tool() {
        let log_path = std::env::temp_dir().join(format!(
            "codex_settle_requires_assistant_output_and_no_outstanding_tool-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(
            &log_path,
            "Running codex_settle_requires_assistant_output_and_no_outstanding_tool\n",
        )
        .unwrap();
        let mut settle = NativeTurnSettle::default();
        let now = std::time::Instant::now();
        let event = |entry_type| {
            SessionFileEvent::new(
                "event".into(),
                entry_type,
                0,
                ah_core::observed_events::AgentType::Codex,
            )
        };
        let assistant = event(SessionEntryType::AgentMessage {
            content: "Done".into(),
            is_thinking: false,
        });
        assert!(
            settle.settled(now + Duration::from_secs(30)).is_none(),
            "silence alone is not turn end"
        );
        settle.observe(
            &event(SessionEntryType::ToolUse {
                tool_name: "shell".into(),
                tool_id: Some("call".into()),
                args: serde_json::json!({}),
            }),
            now,
        );
        settle.observe(&assistant, now);
        assert!(
            settle.settled(now + Duration::from_secs(30)).is_none(),
            "tool still running"
        );
        settle.observe(
            &event(SessionEntryType::ToolResult {
                tool_id: "call".into(),
                content: "ok".into(),
                is_error: false,
            }),
            now,
        );
        settle.observe(&assistant, now);
        assert!(settle.settled(now + Duration::from_secs(4)).is_none());
        assert!(
            settle.settled(now + Duration::from_secs(300)).is_none(),
            "preamble plus long reasoning is still working"
        );
        let mut complete = event(SessionEntryType::Unknown {
            description: "complete".into(),
        });
        complete.raw_json =
            Some(r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#.into());
        settle.observe(&complete, now);
        let awaiting = settle.settled(now).unwrap();
        assert!(
            matches!(&awaiting[0], SessionEvent::SessionAwaitingInput(wait) if wait.request == b"codex-task-complete")
        );
        assert!(
            matches!(&awaiting[1], SessionEvent::SessionAwaitingInputKind(kind) if kind.kind == ah_rest_api_contract::AwaitingInputKind::TurnEnded)
        );
        assert!(
            settle.settled(now + Duration::from_secs(10)).is_none(),
            "one boundary per turn"
        );
        let resume = settle.observe(
            &event(SessionEntryType::UserMessage {
                content: "next".into(),
            }),
            now,
        );
        assert!(matches!(resume, Some(SessionEvent::SessionResumed(_))));
    }
}

/// Ingest a native event on the direct recorder path, including final drain.
async fn feed_direct_session_file_event(
    session: &mut RecordingSession,
    tool_names: &mut HashMap<String, String>,
    projector: &mut ah_agents::NativeSessionApiProjector,
    client: &mut impl SessionEventSink,
    event: &ah_agents::SessionFileEvent,
) {
    feed_session_file_event_into_fusion(session, tool_names, event);
    // Match passthrough's bounded public projection, retaining its tool-name
    // correlation for the entire watcher lifetime (including the final drain).
    if let Some(event) = projector.project(event) {
        if let Err(error) = send_sse_event(client, event).await {
            warn!(%error, "Failed to forward direct native session activity");
        }
    }
}

/// Record and send the `model_selected` event for the model `event` reports,
/// when `reader` reads a new one from it ([`agent_reported_model_reader`]).
async fn report_agent_model(
    session: &RecordingSession,
    client: &mut impl SessionEventSink,
    event_idx: &mut u32,
    reader: Option<&mut ah_agents::ClaudeReportedModel>,
    session_id: Option<&str>,
    event: &ah_agents::SessionFileEvent,
) {
    let Some(model) = reader.and_then(|reader| reader.observe(event)) else {
        return;
    };
    info!(%model, "Native session transcript reports the session's model");
    let selected = agent_reported_model_event(session_id, &model, event.detected_at);
    if let Err(error) =
        write_session_event_record(session, &selected, *event_idx, EVENT_TAG_SESSION_INFO)
    {
        warn!(%error, "Failed to record the agent's reported model");
    }
    *event_idx = event_idx.saturating_add(1);
    if let Err(error) = send_sse_event(client, selected).await {
        warn!(%error, "Failed to forward the agent's reported model");
    }
}

#[cfg(test)]
mod session_metadata_tests {
    use super::{
        RecordArgs, RecordedLlmProxy, SessionEvent, detected_recording_terminal_dimensions,
        explicit_recording_terminal_dimensions, recorder_status_event, session_metadata_event,
        validate_runtime_pty_event,
    };
    use ah_recorder::PtyEvent;
    use clap::Parser;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Only a Claude Code launch that named no model (or the `default`
    /// stand-in) reads its model from the transcript; one that named a model
    /// keeps it, and an agent without a transcript model reads none.
    #[test]
    fn only_a_claude_launch_without_a_model_reads_the_transcript_model() {
        use ah_core::observed_events::AgentType;
        let claude = Some(&AgentType::ClaudeCode);
        assert!(super::agent_reported_model_reader(None, claude).is_some());
        assert!(super::agent_reported_model_reader(Some("default"), claude).is_some());
        assert!(super::agent_reported_model_reader(Some("fable"), claude).is_none());
        assert!(super::agent_reported_model_reader(None, Some(&AgentType::Codex)).is_none());
        assert!(super::agent_reported_model_reader(None, None).is_none());
        // Stamped when the transcript record was read, as its activity is.
        let read_at = chrono::DateTime::from_timestamp_millis(1_800_000_000_123).unwrap();
        let event = super::agent_reported_model_event(Some("s-1"), "claude-test-model", read_at);
        assert_eq!(event.timestamp(), 1_800_000_000_123);
        let SessionEvent::Orchestration(event) = event else {
            panic!("an orchestration event");
        };
        assert_eq!(event.kind, b"model_selected");
        let payload: serde_json::Value =
            serde_json::from_slice(event.payload.as_deref().unwrap()).unwrap();
        assert_eq!(payload["model"], "claude-test-model");
    }

    pub(super) fn write_test_log(test_name: &str, contents: &str) -> PathBuf {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after epoch")
            .as_nanos();
        let dir = PathBuf::from("target/test-logs/ah-tui-record");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!("{test_name}-{}-{now}.log", std::process::id()));
        std::fs::write(&path, contents).expect("write test log");
        path
    }

    fn log_failure_hint(path: &Path) -> String {
        let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("test log: {} ({size} bytes)", path.display())
    }

    /// Bare-minimum `RecordArgs` factory: every field at its parser default,
    /// `command` set to a placeholder so the struct can be constructed.
    /// Tests override only the fields they care about.
    pub(super) fn minimal_record_args() -> RecordArgs {
        RecordArgs {
            launcher_child: false,
            before_teardown: None,
            otel: None,
            anti_halting: None,
            command: "echo".to_string(),
            adoption: Default::default(),
            resume_launch: None,
            launch_sandbox: None,
            direct_events: false,
            args: Vec::new(),
            env_vars: Vec::new(),
            out_file: None,
            brotli_q: 4,
            repo: None,
            cols: None,
            session_id: None,
            agent_software: None,
            agent_model: None,
            agent_version: None,
            follow_native_session: None,
            follow_native_session_in_place: false,
            resume_native_session: None,
            fork_native_session: None,
            fork_native_origin: None,
            process_timeouts_mode: None,
            task_prompt: None,
            workspace_provider: None,
            fs_snapshots: None,
            remote_starting_point: None,
            llm_proxy: None,
            remote_usage: None,
            llm_route_resolved: false,
            rows: None,
            headless: false,
            non_interactive: false,
            overlay_key: 2,
            gutter: None,
            line_numbers: false,
            agent_activity_ui: false,
            hooks_available: false,
            no_monitoring: false,
            task_manager_socket: None,
            daemon_unreachable_after: None,
            terminal_status: None,
            stop_signal_handover: Default::default(),
            ah_version: None,
            passthrough: false,
            cmd: None,
            session_socket: None,
            private_session_socket: false,
            parent_recorder_socket: None,
            runner_manifest: None,
            supervision: Default::default(),
            notification_socket: None,
            initial_input: None,
            initial_input_delay_ms: 750,
            initial_input_submit_delay_ms: 500,
            native_tui_auto_answer: false,
            session_state_dir: None,
            agent_home: None,
            auto_answer: None,
            safety_prompt_notifier: None,
            proxy_silence_notifier: None,
            silence_investigator: None,
            unattended_launch: false,
            one_shot_agent: None,
            overload_resume: None,
        }
    }

    /// M16 (SVSB-AREQ16, ACM-AREQ2): the live recorder asks the capability
    /// model what its agent's screen shows at the version the launcher
    /// probed: agy 1.3.5 shows its model; Claude Code shows none; an agy
    /// launch whose version is unknown has no record, so nothing is hidden.
    #[test]
    fn m16_the_recorded_agent_and_version_name_its_screen_facts() {
        use ah_scenario_format::agent_question::ScreenFact;
        let facts = |software: &str, version: Option<&str>| {
            let mut args = minimal_record_args();
            args.agent_software = Some(software.to_string());
            args.agent_version = version.map(str::to_string);
            super::recorded_status_row_facts(&args).agent_screen_facts
        };
        assert_eq!(facts("agy", Some("1.3.5")), &[ScreenFact::Model]);
        assert_eq!(facts("agy", Some("1.6.0")), &[ScreenFact::Model]);
        assert!(facts("agy", None).is_empty());
        assert!(facts("claude", Some("2.1.312")).is_empty());
    }

    #[test]
    fn record_dimension_detection_uses_recorder_fallback_for_zero_size() {
        let detected = detected_recording_terminal_dimensions(Ok::<_, ()>((0, 0)));
        let log_path = write_test_log(
            "record-dimension-detection-zero-size",
            &format!("query=Ok((0, 0))\ndetected={detected:?}\nexpected=(120, 40)\n"),
        );
        assert_eq!(detected, (120, 40), "{}", log_failure_hint(&log_path));
    }

    /// The retired `--gutter` and `--line-numbers` still parse, so existing
    /// launch lines keep working, and are hidden from the help
    /// (`specs/ah-agent-record.md` §3).
    #[test]
    fn record_args_accept_the_retired_gutter_options() {
        let mut log = String::new();
        for argv in [
            &["record", "--gutter", "left", "true"][..],
            &["record", "--gutter", "right", "--line-numbers", "true"],
            &["record", "--gutter=none", "true"],
            &["record", "--line-numbers", "true"],
        ] {
            let parsed = RecordArgs::try_parse_from(argv);
            log.push_str(&format!(
                "argv={argv:?}\nresult={:?}\n",
                parsed.as_ref().err()
            ));
            let parsed = parsed.unwrap_or_else(|error| {
                let path = write_test_log("record-args-retired-gutter", &log);
                panic!(
                    "{argv:?} must still parse: {error}; {}",
                    log_failure_hint(&path)
                )
            });
            assert_eq!(parsed.command, "true", "{argv:?}");
        }

        let mut command = <RecordArgs as clap::CommandFactory>::command();
        let help = command.render_long_help().to_string();
        log.push_str(&format!("help:\n{help}\n"));
        let path = write_test_log("record-args-retired-gutter", &log);
        assert!(
            !help.contains("--gutter") && !help.contains("--line-numbers"),
            "the retired options must not be offered in the help; {}",
            log_failure_hint(&path)
        );
    }

    #[test]
    fn record_args_reject_explicit_zero_dimensions() {
        let mut outcomes = Vec::new();
        for axis in ["--cols", "--rows"] {
            let rendered = RecordArgs::try_parse_from(["record", axis, "0", "true"])
                .err()
                .map(|error| error.to_string());
            outcomes.push((axis, rendered));
        }
        let log_contents = outcomes
            .iter()
            .map(|(axis, rendered)| format!("axis={axis}\nresult={rendered:?}\n"))
            .collect::<String>();
        let log_path = write_test_log("record-args-zero-dimensions", &log_contents);

        for (axis, rendered) in outcomes {
            let rendered = rendered.unwrap_or_else(|| {
                panic!(
                    "zero terminal dimension was accepted for {axis}; {}",
                    log_failure_hint(&log_path)
                )
            });
            assert!(
                rendered.contains("terminal dimension must be an integer greater than zero"),
                "unexpected parser error for {axis}: {rendered}; {}",
                log_failure_hint(&log_path)
            );
        }
    }

    #[test]
    fn programmatic_record_args_reject_partial_zero_dimensions() {
        let outcomes = [
            (
                Some(0),
                None,
                explicit_recording_terminal_dimensions(Some(0), None),
            ),
            (
                None,
                Some(0),
                explicit_recording_terminal_dimensions(None, Some(0)),
            ),
        ];
        let log_contents = outcomes
            .iter()
            .map(|(cols, rows, result)| format!("cols={cols:?} rows={rows:?} result={result:?}\n"))
            .collect::<String>();
        let log_path = write_test_log("programmatic-record-args-partial-zero", &log_contents);

        for (cols, rows, result) in outcomes {
            assert!(
                result.is_err(),
                "programmatic dimensions cols={cols:?} rows={rows:?} were accepted; {}",
                log_failure_hint(&log_path)
            );
        }
    }

    #[test]
    fn runtime_resize_events_reject_zero_dimensions() {
        let outcomes = [
            PtyEvent::Resize { cols: 0, rows: 40 },
            PtyEvent::Resize { cols: 120, rows: 0 },
            PtyEvent::Resize { cols: 0, rows: 0 },
        ]
        .map(|event| {
            let result = validate_runtime_pty_event(&event);
            (event, result)
        });
        let valid = validate_runtime_pty_event(&PtyEvent::Resize {
            cols: 120,
            rows: 40,
        });
        let log_contents = outcomes
            .iter()
            .map(|(event, result)| format!("event={event:?} result={result:?}\n"))
            .chain(std::iter::once(format!(
                "event=Resize {{ cols: 120, rows: 40 }} result={valid:?}\n"
            )))
            .collect::<String>();
        let log_path = write_test_log("runtime-resize-events-zero-dimensions", &log_contents);

        for (event, result) in outcomes {
            assert!(
                result.is_err(),
                "invalid runtime event {event:?} was accepted; {}",
                log_failure_hint(&log_path)
            );
        }
        assert!(
            valid.is_ok(),
            "valid runtime resize was rejected; {}",
            log_failure_hint(&log_path)
        );
    }

    /// The recorder stamps its events in milliseconds, so the daemon reads a
    /// recorded session's start and end at full resolution.
    ///
    /// A seconds stamp floored every recorded session's `started_at` (and
    /// `createdAt`) to the whole second, because a session's start is the
    /// earliest of its events, so sessions started within the same second
    /// could not be ordered by their start. Fails if any of the events the
    /// recorder sends the daemon is stamped in a coarser unit.
    #[test]
    fn recorder_events_are_stamped_in_milliseconds() {
        let before = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap();
        let mut args = minimal_record_args();
        args.agent_software = Some("claude".to_string());
        args.agent_model = Some("default".to_string());
        let SessionEvent::Orchestration(metadata) =
            session_metadata_event(&args).expect("metadata event must be emitted")
        else {
            panic!("expected an Orchestration event");
        };
        let SessionEvent::Status(running) =
            recorder_status_event(ah_domain_types::TaskState::Running)
        else {
            panic!("expected a Status event");
        };
        let after = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap();
        for (what, stamp) in [
            ("session_metadata", metadata.timestamp),
            ("running status", running.timestamp),
        ] {
            assert!(
                (before..=after).contains(&stamp),
                "the {what} event is stamped {stamp}, not a millisecond instant in \
                 {before}..={after}"
            );
        }
    }

    /// Bug C: `session_metadata_event` must carry `workspace_path` in the
    /// payload whenever the launcher supplies one (`RecordArgs.repo`).
    /// Without this the REST consumer falls back to the `/tmp/workspace`
    /// placeholder for every legacy/event-only session — exactly the
    /// symptom an external observer hit on the 2026-05-30 campaign.
    #[test]
    fn session_metadata_event_emits_workspace_path_when_repo_set() {
        let mut args = minimal_record_args();
        args.agent_software = Some("claude".to_string());
        args.agent_model = Some("default".to_string());
        args.repo = Some("/home/me/.cache/ah/git-worktrees/ah_123_456_0_main".to_string());

        let event = session_metadata_event(&args).expect("metadata event must be emitted");
        let SessionEvent::Orchestration(orchestration) = event else {
            panic!("expected an Orchestration event");
        };
        assert_eq!(orchestration.kind, b"session_metadata".to_vec());
        let raw = orchestration.payload.expect("payload must be set");
        let payload: serde_json::Value =
            serde_json::from_slice(&raw).expect("payload must be valid JSON");
        assert_eq!(
            payload["workspace_path"].as_str(),
            Some("/home/me/.cache/ah/git-worktrees/ah_123_456_0_main"),
            "payload must carry workspace_path: {payload}"
        );
        // The pre-existing agent field must still be present so downstream
        // `legacy_session_agent_from_events` continues to extract it.
        assert!(
            payload["agent"].is_object(),
            "payload must still carry agent: {payload}"
        );
    }

    /// Remote LLM Proxy M5 (decision Q15): `AH_RECORD_LLM_PROXY` becomes
    /// `session_metadata.llm_proxy` with exactly the url and the capture
    /// session id; without it (or with a malformed or token-bearing value)
    /// the field is absent.
    #[test]
    fn session_metadata_event_emits_llm_proxy_when_set() {
        let log = write_test_log(
            "session-metadata-llm-proxy",
            "verifies session metadata records the remote LLM proxy url and capture session id, \
             and nothing else, only when AH_RECORD_LLM_PROXY is set\n",
        );
        let payload_of = |args: &RecordArgs| -> serde_json::Value {
            let event = session_metadata_event(args).expect("metadata event must be emitted");
            let SessionEvent::Orchestration(orchestration) = event else {
                panic!(
                    "expected an Orchestration event; {}",
                    log_failure_hint(&log)
                );
            };
            serde_json::from_slice(&orchestration.payload.expect("payload")).expect("JSON payload")
        };
        let mut args = minimal_record_args();
        args.agent_software = Some("claude".to_string());

        // Unset: no field (negative control).
        let payload = payload_of(&args);
        assert!(
            payload.get("llm_proxy").is_none(),
            "no llm_proxy without the variable: {payload}; {}",
            log_failure_hint(&log)
        );

        // Set: exactly the two values.
        let recorded = RecordedLlmProxy {
            url: "https://proxy.example.com:18443".to_string(),
            capture_session_id: "0190f1d2-3a4b-7c5d-8e6f-0123456789ab".to_string(),
            placeholder: None,
            capture_request: None,
        };
        args.llm_proxy = Some(recorded.to_env_value());
        let payload = payload_of(&args);
        assert_eq!(
            payload["llm_proxy"],
            serde_json::json!({
                "url": "https://proxy.example.com:18443",
                "capture_session_id": "0190f1d2-3a4b-7c5d-8e6f-0123456789ab",
            }),
            "llm_proxy carries the url and the capture session id: {payload}; {}",
            log_failure_hint(&log)
        );

        // A held login's placeholder descriptor travels to the inner launch
        // (it round-trips through the variable) but is not recorded.
        let held = RecordedLlmProxy {
            placeholder: Some(
                serde_json::json!({ "shape": "grok-oidc", "issuer": "https://auth.x.ai", "client_id": "c" }),
            ),
            ..recorded.clone()
        };
        assert_eq!(
            RecordedLlmProxy::parse(&held.to_env_value()).as_ref(),
            Some(&held),
            "the placeholder descriptor round-trips; {}",
            log_failure_hint(&log)
        );
        args.llm_proxy = Some(held.to_env_value());
        let payload = payload_of(&args);
        assert!(
            payload["llm_proxy"].get("placeholder").is_none()
                && !payload.to_string().contains("grok-oidc"),
            "the placeholder is not recorded: {payload}; {}",
            log_failure_hint(&log)
        );
        // LRC-AREQ5: the capture-session request travels to the inner launch
        // the same way, and is not recorded either; a non-object is refused.
        let with_request = RecordedLlmProxy {
            capture_request: Some(
                serde_json::json!({ "ah_session_id": "agent-start-x", "agent": "claude" }),
            ),
            ..recorded.clone()
        };
        assert_eq!(
            RecordedLlmProxy::parse(&with_request.to_env_value()).as_ref(),
            Some(&with_request),
            "the capture-session request round-trips; {}",
            log_failure_hint(&log)
        );
        args.llm_proxy = Some(with_request.to_env_value());
        let payload = payload_of(&args);
        assert!(
            !payload.to_string().contains("agent-start-x"),
            "the capture-session request is not recorded: {payload}; {}",
            log_failure_hint(&log)
        );
        assert_eq!(
            RecordedLlmProxy::parse(
                r#"{"url":"https://proxy.example.com","capture_session_id":"abc","capture_request":"x"}"#
            ),
            None,
            "a capture-session request that is not an object is refused; {}",
            log_failure_hint(&log)
        );
        // A placeholder that is not a small object is refused whole.
        let oversized = format!(
            r#"{{"url":"https://proxy.example.com","capture_session_id":"abc","placeholder":{{"shape":"{}"}}}}"#,
            "x".repeat(2048)
        );
        for bad in [
            r#"{"url":"https://proxy.example.com","capture_session_id":"abc","placeholder":"x"}"#,
            oversized.as_str(),
        ] {
            assert!(
                RecordedLlmProxy::parse(bad).is_none(),
                "a malformed placeholder is refused; {}",
                log_failure_hint(&log)
            );
        }

        // A value carrying anything else (a token) is refused whole, and a
        // malformed one is ignored: neither is recorded.
        for bad in [
            r#"{"url":"https://proxy.example.com","capture_session_id":"abc","token":"ahpx_fake"}"#,
            r#"{"url":"http://proxy.example.com","capture_session_id":"abc"}"#,
            r#"{"url":"https://proxy.example.com","capture_session_id":"a:b"}"#,
            "not json",
        ] {
            args.llm_proxy = Some(bad.to_string());
            let payload = payload_of(&args);
            assert!(
                payload.get("llm_proxy").is_none() && !payload.to_string().contains("ahpx_fake"),
                "{bad} must not be recorded: {payload}; {}",
                log_failure_hint(&log)
            );
        }
    }

    #[test]
    fn session_metadata_event_emits_task_prompt_when_set() {
        let log = write_test_log(
            "session-metadata-task-prompt",
            "verifies foreground session metadata carries a non-empty task prompt for REST/WebUI inspection\n",
        );
        let mut args = minimal_record_args();
        args.agent_software = Some("codex".to_string());
        args.agent_model = Some("gpt-5.5".to_string());
        args.task_prompt = Some("  Review VM session startup  ".to_string());

        let event = session_metadata_event(&args).expect("metadata event must be emitted");
        let SessionEvent::Orchestration(orchestration) = event else {
            panic!(
                "expected an Orchestration event; {}",
                log_failure_hint(&log)
            );
        };
        let raw = orchestration
            .payload
            .unwrap_or_else(|| panic!("payload must be set; {}", log_failure_hint(&log)));
        let payload: serde_json::Value = serde_json::from_slice(&raw).unwrap_or_else(|error| {
            panic!(
                "payload must be valid JSON: {error}; {}",
                log_failure_hint(&log)
            )
        });

        assert_eq!(
            payload["task_prompt"].as_str(),
            Some("Review VM session startup"),
            "payload must carry trimmed task_prompt: {payload}; {}",
            log_failure_hint(&log)
        );
    }

    /// The launcher's detected agent version and `--model` are what the
    /// session's metadata records; without them it records the `latest` and
    /// `default` stand-ins, which no reader takes for values.
    #[test]
    fn session_metadata_event_records_the_detected_agent_version() {
        let log = write_test_log(
            "session-metadata-agent-version",
            "verifies session_metadata.agent carries the launcher's detected version and model\n",
        );
        let agent_of = |args: &RecordArgs| -> serde_json::Value {
            let event = session_metadata_event(args).expect("metadata event must be emitted");
            let SessionEvent::Orchestration(orchestration) = event else {
                panic!(
                    "expected an Orchestration event; {}",
                    log_failure_hint(&log)
                );
            };
            let payload: serde_json::Value =
                serde_json::from_slice(&orchestration.payload.expect("payload")).expect("JSON");
            payload["agent"].clone()
        };
        let mut args = minimal_record_args();
        args.agent_software = Some("claude".to_string());
        let agent = agent_of(&args);
        assert_eq!(
            agent["agent"]["version"],
            "latest",
            "{agent}; {}",
            log_failure_hint(&log)
        );
        assert_eq!(
            agent["model"],
            "default",
            "{agent}; {}",
            log_failure_hint(&log)
        );
        args.agent_version = Some(" 1.2.3 ".to_string());
        args.agent_model = Some("opus".to_string());
        let agent = agent_of(&args);
        assert_eq!(
            agent["agent"]["version"],
            "1.2.3",
            "{agent}; {}",
            log_failure_hint(&log)
        );
        assert_eq!(
            agent["model"],
            "opus",
            "{agent}; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    fn session_metadata_event_emits_workspace_provider_when_set() {
        let log = write_test_log(
            "session-metadata-workspace-provider",
            "verifies review/session launchers can label remote workspace providers in recorder metadata\n",
        );
        let mut args = minimal_record_args();
        args.agent_software = Some("claude".to_string());
        args.workspace_provider = Some("  remote-vm  ".to_string());

        let event = session_metadata_event(&args).expect("metadata event must be emitted");
        let SessionEvent::Orchestration(orchestration) = event else {
            panic!(
                "expected an Orchestration event; {}",
                log_failure_hint(&log)
            );
        };
        let raw = orchestration
            .payload
            .unwrap_or_else(|| panic!("payload must be set; {}", log_failure_hint(&log)));
        let payload: serde_json::Value = serde_json::from_slice(&raw).unwrap_or_else(|error| {
            panic!(
                "payload must be valid JSON: {error}; {}",
                log_failure_hint(&log)
            )
        });

        assert_eq!(
            payload["workspace_provider"].as_str(),
            Some("remote-vm"),
            "payload must carry trimmed workspace_provider: {payload}; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    fn session_metadata_event_records_the_fs_snapshots_selector() {
        let log = write_test_log(
            "session-metadata-fs-snapshots",
            "verifies the launch's --fs-snapshots reaches the recorder metadata, where a session \
             view reads whether snapshots are disabled\n",
        );
        let mut args = minimal_record_args();
        args.agent_software = Some("claude".to_string());
        args.fs_snapshots = Some("disable".to_string());

        let Some(SessionEvent::Orchestration(orchestration)) = session_metadata_event(&args) else {
            panic!(
                "expected an Orchestration event; {}",
                log_failure_hint(&log)
            );
        };
        let payload: serde_json::Value =
            serde_json::from_slice(&orchestration.payload.unwrap_or_default()).unwrap_or_default();
        assert_eq!(
            payload["fs_snapshots"].as_str(),
            Some("disable"),
            "payload must carry fs_snapshots: {payload}; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    fn test_remote_session_metadata_records_starting_point_mode() {
        let log = write_test_log(
            "remote-session-metadata-starting-point-mode",
            "verifies remote session metadata carries remote mode and starting-point behavior\n",
        );
        let mut args = minimal_record_args();
        args.agent_software = Some("codex".to_string());
        args.remote_starting_point = Some(
            serde_json::json!({
                "transport": "ssh",
                "mode": "agentharborfs",
                "server_mode": "agentharborfs",
                "starting_point": {
                    "managed": false,
                    "selector": null,
                    "behavior": "overlay-no-managed-starting-point"
                }
            })
            .to_string(),
        );

        let event = session_metadata_event(&args).expect("metadata event must be emitted");
        let SessionEvent::Orchestration(orchestration) = event else {
            panic!(
                "expected an Orchestration event; {}",
                log_failure_hint(&log)
            );
        };
        let raw = orchestration
            .payload
            .unwrap_or_else(|| panic!("payload must be set; {}", log_failure_hint(&log)));
        let payload: serde_json::Value = serde_json::from_slice(&raw).unwrap_or_else(|error| {
            panic!(
                "payload must be valid JSON: {error}; {}",
                log_failure_hint(&log)
            )
        });

        let remote = &payload["remote_starting_point"];
        assert_eq!(
            remote["transport"].as_str(),
            Some("ssh"),
            "payload must record remote transport without target/auth details: {payload}; {}",
            log_failure_hint(&log)
        );
        assert_eq!(
            remote["mode"].as_str(),
            Some("agentharborfs"),
            "payload must record selected remote mode: {payload}; {}",
            log_failure_hint(&log)
        );
        assert_eq!(
            remote["starting_point"]["managed"].as_bool(),
            Some(false),
            "payload must record no managed starting point for accepted remote overlay launches: {payload}; {}",
            log_failure_hint(&log)
        );
        assert_eq!(
            remote["starting_point"]["behavior"].as_str(),
            Some("overlay-no-managed-starting-point"),
            "payload must record explicit remote starting-point behavior: {payload}; {}",
            log_failure_hint(&log)
        );
        assert!(
            remote.get("host").is_none() && remote.get("auth").is_none(),
            "remote metadata must not include host or auth material: {payload}; {}",
            log_failure_hint(&log)
        );
    }

    /// Backward-compat: when the launcher has no `repo` (older code paths,
    /// or recordings created before this commit), the event must still be
    /// emitted and must NOT carry an empty `workspace_path` string —
    /// otherwise the consumer would think a real value was provided.
    #[test]
    fn session_metadata_event_omits_workspace_path_when_repo_absent_or_blank() {
        for repo in [None, Some(String::new()), Some("   ".to_string())] {
            let mut args = minimal_record_args();
            args.agent_software = Some("claude".to_string());
            args.repo = repo.clone();

            let event = session_metadata_event(&args).expect("event still emitted");
            let SessionEvent::Orchestration(orchestration) = event else {
                panic!("expected an Orchestration event for repo={repo:?}");
            };
            let raw = orchestration.payload.expect("payload set");
            let payload: serde_json::Value = serde_json::from_slice(&raw).expect("payload JSON");
            assert!(
                payload.get("workspace_path").is_none(),
                "workspace_path must be omitted for repo={repo:?}, got payload={payload}"
            );
        }
    }
}

/// The usage records of the finalized recording at `path`, queued as the
/// session events a viewer folds in (`crate::view_model::recorded_usage_events`);
/// `None` when the recording cannot be read or holds none.
pub fn recorded_usage_event_feed(
    path: &std::path::Path,
) -> Option<crossbeam_channel::Receiver<ah_core::SessionEvent>> {
    let events = match ah_recorder::AhrReader::new(path).and_then(|mut r| r.read_all_events()) {
        Ok(events) => events,
        Err(error) => {
            warn!(%error, path = %path.display(), "cannot read the recording's usage records");
            return None;
        }
    };
    let usage = crate::view_model::recorded_usage_events(&events);
    if usage.is_empty() {
        return None;
    }
    let (tx, rx) = crossbeam_channel::unbounded();
    for event in usage {
        // The receiver is held right here; a send cannot fail.
        let _ = tx.send(event);
    }
    Some(rx)
}

/// [`recorded_usage_event_feed`] followed by the recording's lineage
/// (`crate::lineage::recorded_lineage_event`): the cost of the earlier
/// sessions its conversation continues, from the local daemon's store, or a
/// partial one when the store is out of reach and the launch resumed.
pub async fn recorded_usage_event_feed_with_lineage(
    path: &std::path::Path,
) -> Option<crossbeam_channel::Receiver<ah_core::SessionEvent>> {
    let events: Vec<ah_core::SessionEvent> = recorded_usage_event_feed(path)?.try_iter().collect();
    let lineage = crate::lineage::recorded_lineage_event(&events).await;
    let (tx, rx) = crossbeam_channel::unbounded();
    for event in events.into_iter().chain(lineage) {
        // The receiver is held right here; a send cannot fail.
        let _ = tx.send(event);
    }
    Some(rx)
}

/// Record an overload-resume event the driver produced
/// (`overload_resume_driver`) in the AHR, as the next agent event.
fn record_overload_resume_event(
    session: &RecordingSession,
    sinks: &mut impl SessionEventSink,
    event: &SessionEvent,
    event_idx: &mut u32,
) {
    let tag = ah_recorder::format::session_event_kind_tag(event);
    if let Err(error) = write_session_event_record(session, event, *event_idx, tag) {
        warn!(%error, "Failed to record an overload-resume event");
    }
    // The live view's fold counts a resumed overload
    // (`specs/Prevented-Halts-Metric.md`, "Resumed after an overload").
    sinks.show(event.clone());
    *event_idx = event_idx.saturating_add(1);
}

fn write_session_event_record(
    session: &RecordingSession,
    event: &SessionEvent,
    event_idx: u32,
    event_kind_tag: u8,
) -> Result<()> {
    // OpenTelemetry (M3): every recorded event drives the session's turn
    // model and prevented-halts count (`ah_recorder::telemetry`).
    if let Some(telemetry) = session.telemetry() {
        telemetry.observe_session_event(event);
    }
    let payload = serde_json::to_vec(event)?;
    session.append_record(ah_recorder::Record::AgentEvent(RecAgentEvent::new(
        ah_recorder::now_ns(),
        event_idx,
        event_kind_tag,
        payload,
    )))?;
    // HD-AREQ6: a turn that ends after an overload hand-off opens an
    // overload-resume episode, written right after the event that ended it
    // (`ah_recorder::overload_resume`). The episode event opens nothing
    // further, so this does not recurse past one level.
    if let Some(episode) = session.overload_resume().observe(event) {
        let tag = ah_recorder::format::session_event_kind_tag(&episode);
        write_session_event_record(session, &episode, event_idx, tag)?;
    }
    Ok(())
}

/// Write one event of the notification listener (an `LlmRequest`, a body
/// chunk, a traffic-source record, …) to the AHR, and send it on by
/// [`listener_event_route`]: to the daemon and the live view when the hub
/// needs it, to the live view alone when the prevented-halts fold reads it.
/// It is sent even when the AHR write fails, whose error is returned.
fn record_listener_event(
    session: &RecordingSession,
    daemon: &mut impl SessionEventSink,
    event: &SessionEvent,
    event_idx: u32,
) -> Result<()> {
    let written = write_session_event_record(session, event, event_idx, EVENT_TAG_AGENT_MESSAGE);
    match listener_event_route(event) {
        ListenerEventRoute::Deliver => daemon.deliver(event.clone()),
        ListenerEventRoute::Show => daemon.show(event.clone()),
        ListenerEventRoute::RecordOnly => {}
    }
    written
}

/// Join the notification listener (within `listener_timeout`), then write
/// every event it queued with `write_event`, which answers whether it wrote
/// the event (a usage record the live usage feed already counted is not
/// written). Returns how many of those were `LlmRequest`s.
async fn drain_post_exit_llm_request_events<F>(
    listener_task: Option<tokio::task::JoinHandle<()>>,
    llm_request_event_rx: &mut mpsc::UnboundedReceiver<SessionEvent>,
    agent_event_idx: &mut u32,
    listener_timeout: Duration,
    mut write_event: F,
) -> usize
where
    F: FnMut(&SessionEvent, u32) -> Result<bool>,
{
    if let Some(mut task) = listener_task {
        tokio::select! {
            result = &mut task => {
                if let Err(error) = result {
                    warn!(%error, "Notification listener task failed during post-exit drain");
                }
            }
            _ = tokio::time::sleep(listener_timeout) => {
                warn!(
                    timeout_ms = listener_timeout.as_millis(),
                    "Timed out waiting for notification listener to finish; aborting listener"
                );
                task.abort();
                let _ = task.await;
            }
        }
    }

    let mut drained = 0usize;
    while let Ok(event) = llm_request_event_rx.try_recv() {
        match write_event(&event, *agent_event_idx) {
            Err(error) => warn!(%error, "Failed to write queued LLM request event to AHR"),
            Ok(false) => {}
            Ok(true) => {
                *agent_event_idx = agent_event_idx.saturating_add(1);
                // Only requests count: the queue also carries traffic-source
                // records and bodies, and the count decides whether the
                // capture artifacts must be read to recover lost requests.
                if matches!(event, SessionEvent::LlmRequest(_)) {
                    drained += 1;
                }
            }
        }
    }
    drained
}

#[derive(serde::Deserialize)]
struct RequestCaptureRecord {
    method: Option<String>,
    origin_host: String,
    path: String,
}

mod capture_artifacts;
use capture_artifacts::{
    available_llm_request_events_from_capture_artifacts, llm_request_events_from_capture_artifacts,
};

fn session_event_from_capture(
    capture: &RequestCaptureRecord,
    request_body: &[u8],
    response_body: &[u8],
    encoder: &mut ah_llm_cost::ObservationEncoder,
) -> Option<SessionEvent> {
    if capture.method.as_deref().is_some_and(|method| method != "POST") {
        return None;
    }

    let data = llm_api_call_data_from_capture(capture, request_body, response_body, encoder)?;
    Some(session_event_from_llm_api_call(data, None))
}

/// A fresh observation stream for one pass over a capture directory. The id
/// is derived from the directory so re-reading the same artifacts numbers the
/// same requests the same way.
fn capture_artifact_encoder(out_dir: &Path) -> ah_llm_cost::ObservationEncoder {
    ah_llm_cost::ObservationEncoder::new(format!("capture-artifacts:{}", out_dir.display()))
}

/// The EP16 remote-compaction label of a captured request, mirroring
/// `llm_api_proxy::compaction::remote_compaction` (this crate does not depend
/// on the proxy): `responses_compact` for the `/responses/compact` endpoint,
/// `compaction_trigger` for a Responses input carrying that item, else empty.
fn remote_compaction_label(path: &str, request: Option<&serde_json::Value>) -> Vec<u8> {
    let path = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    if path.ends_with("/responses/compact") {
        return b"responses_compact".to_vec();
    }
    let triggered = request
        .and_then(|body| body.get("input"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                item.get("type").and_then(serde_json::Value::as_str) == Some("compaction_trigger")
            })
        });
    if triggered {
        b"compaction_trigger".to_vec()
    } else {
        Vec::new()
    }
}

fn llm_api_call_data_from_capture(
    capture: &RequestCaptureRecord,
    request_body: &[u8],
    response_body: &[u8],
    encoder: &mut ah_llm_cost::ObservationEncoder,
) -> Option<ah_core::expected_events_client::LlmApiCallData> {
    let request_json = serde_json::from_slice::<serde_json::Value>(request_body).ok();
    let response_json_values = response_json_values(response_body);
    // The shared normaliser (EP14): the path names the dialect, a streamed
    // response's usage pieces are deep-merged.
    let dialect = ah_llm_cost::UsageDialect::from_path(&capture.path);
    let usage = ah_llm_cost::response_usage(response_body);
    let typed = usage.as_ref().map(|usage| {
        ah_llm_cost::normalize_usage(
            dialect,
            usage,
            ah_domain_types::TokenUsageSource::ProxyResponse,
        )
    });
    let model = request_json
        .as_ref()
        .and_then(|value| value.get("model"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .or_else(|| model_from_request_path(&capture.path))
        .unwrap_or_default();
    let message_count = request_json.as_ref().and_then(message_count_from_request).unwrap_or(0);
    if model.is_empty() && message_count == 0 {
        return None;
    }
    let has_tool_calls = response_json_values.iter().any(response_has_tool_calls);
    let breakdown = typed.as_ref().map(ah_llm_cost::UsageBreakdown::from_usage).unwrap_or_default();
    let cache_observation_json = request_json
        .as_ref()
        .and_then(|request| encoder.observe(dialect, &model, request))
        .and_then(|observation| serde_json::to_vec(&observation).ok())
        .unwrap_or_default();

    Some(ah_core::expected_events_client::LlmApiCallData {
        // The recorder stamps its own session on events it writes; this
        // reconstruction knows only the provider host.
        session_id: Vec::new(),
        provider_host: capture.origin_host.as_bytes().to_vec(),
        model: model.into_bytes(),
        message_count,
        has_tool_calls,
        input_tokens: typed.as_ref().and_then(|usage| usage.input_tokens).unwrap_or(0),
        output_tokens: typed.as_ref().and_then(|usage| usage.output_tokens).unwrap_or(0),
        raw_usage_json: usage.and_then(|usage| serde_json::to_vec(&usage).ok()).unwrap_or_default(),
        response_summary: response_json_values
            .iter()
            .find_map(response_text_summary)
            .unwrap_or_default()
            .into_bytes(),
        received_at_ns: ah_recorder::now_ns(),
        // The local TUI recorder reconstructs the call from raw HTTP bodies and
        // has no proxy-side timing context, so the wait-timing fields are 0.
        request_started_at_ns: 0,
        latency_ms: 0,
        credential_wait_ms: 0,
        rate_limit_wait_ms: 0,
        // The local TUI recorder reconstructs the call from raw HTTP bodies and
        // has no view of the proxy's active credential account, so it is left
        // unattributed here.
        serving_credential_account: Vec::new(),
        task_id: Vec::new(),
        cache_read_tokens: breakdown.cache_read,
        cache_write_tokens: breakdown.cache_write(),
        cache_write_5m_tokens: breakdown.cache_write_5m,
        cache_write_1h_tokens: breakdown.cache_write_1h,
        cache_observation_json,
        // A remote compaction (EP16) is a Responses request to the compaction
        // endpoint, or one whose input carries a `compaction_trigger` item.
        remote_compaction: remote_compaction_label(&capture.path, request_json.as_ref()),
        // Reconstructed from plaintext artifacts, not from a captured exchange.
        exchange_id: Vec::new(),
        ..Default::default()
    })
}

fn response_json_values(response_body: &[u8]) -> Vec<serde_json::Value> {
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(response_body) {
        return vec![value];
    }
    let Ok(text) = std::str::from_utf8(response_body) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| line.trim_start().strip_prefix("data:"))
        .map(str::trim)
        .filter(|data| !data.is_empty() && *data != "[DONE]")
        .filter_map(|data| serde_json::from_str::<serde_json::Value>(data).ok())
        .collect()
}

fn model_from_request_path(path: &str) -> Option<String> {
    let path = path.split('?').next().unwrap_or(path);
    let (_, model_method) = path.split_once("/models/")?;
    let model = model_method.split(':').next().unwrap_or(model_method);
    (!model.is_empty()).then(|| model.to_string())
}

fn message_count_from_request(value: &serde_json::Value) -> Option<u32> {
    value
        .get("messages")
        .or_else(|| value.get("contents"))
        .and_then(serde_json::Value::as_array)
        .map(|items| items.len() as u32)
        .or_else(|| {
            value.get("input").and_then(|input| {
                input
                    .as_array()
                    .map(|items| items.len() as u32)
                    .or_else(|| input.as_str().filter(|text| !text.trim().is_empty()).map(|_| 1))
            })
        })
}

fn response_has_tool_calls(value: &serde_json::Value) -> bool {
    json_contains_key(value, "functionCall")
        || json_contains_key(value, "tool_calls")
        || json_contains_key(value, "tool_use")
}

fn response_text_summary(value: &serde_json::Value) -> Option<String> {
    value
        .get("text")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .or_else(|| match value {
            serde_json::Value::Array(items) => items.iter().find_map(response_text_summary),
            serde_json::Value::Object(map) => map.values().find_map(response_text_summary),
            _ => None,
        })
}

fn json_contains_key(value: &serde_json::Value, needle: &str) -> bool {
    match value {
        serde_json::Value::Array(items) => items.iter().any(|item| json_contains_key(item, needle)),
        serde_json::Value::Object(map) => {
            map.contains_key(needle) || map.values().any(|item| json_contains_key(item, needle))
        }
        _ => false,
    }
}

fn should_recover_request_capture_artifacts(
    transparent_request_capture_active: bool,
    llm_request_events_written: usize,
    out_dir: Option<&Path>,
    explicit_out_dir: bool,
) -> bool {
    llm_request_events_written == 0
        && (transparent_request_capture_active
            || explicit_out_dir
            || out_dir.is_some_and(|path| path.join("captures.ndjson").is_file() || path.is_dir()))
}

fn env_var_value<'a>(env_vars: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env_vars.iter().find_map(|(env_key, value)| {
        (env_key == key && !value.trim().is_empty()).then_some(value.as_str())
    })
}

/// Whether the recorded child's environment *requires* transparent capture
/// (`AH_REQUEST_CAPTURE=1`/`required`, see
/// [`ah_agents::request_capture::RequestCaptureSetting`]).
fn request_capture_required_in_env_vars(env_vars: &[(String, String)]) -> bool {
    RequestCaptureSetting::from_value(env_var_value(env_vars, REQUEST_CAPTURE_ENV))
        == RequestCaptureSetting::Required
}

/// Whether the recording was told that capture is required, by the recorder's
/// own environment or the recorded child's.
///
/// This is deliberately the explicit requirement, not the default: it forces
/// the command-trace shim into the recorded command and makes the recorder
/// wait for capture artifacts even when none appeared. A default capture
/// wrapper injects its own shim, and its artifacts are recovered from the
/// output directory it creates (`should_recover_request_capture_artifacts`),
/// so a default launch that captured nothing does not wait for them.
fn transparent_request_capture_active_from_env(env_vars: &[(String, String)]) -> bool {
    RequestCaptureSetting::from_env(request_capture::process_env) == RequestCaptureSetting::Required
        || request_capture_required_in_env_vars(env_vars)
}

fn request_capture_out_dir_from_env_vars(env_vars: &[(String, String)]) -> Option<PathBuf> {
    env_var_value(env_vars, "AH_REQUEST_CAPTURE_OUT_DIR").map(PathBuf::from)
}

fn request_capture_out_dir_from_env(env_vars: &[(String, String)]) -> Option<PathBuf> {
    env::var_os("AH_REQUEST_CAPTURE_OUT_DIR")
        .map(PathBuf::from)
        .or_else(|| request_capture_out_dir_from_env_vars(env_vars))
}

fn resolve_request_capture_out_dir(
    env_out_dir: Option<PathBuf>,
    recording_path: Option<&Path>,
) -> Option<PathBuf> {
    env_out_dir.or_else(|| {
        recording_path
            .and_then(Path::parent)
            .map(|parent| parent.join("request-capture"))
    })
}

async fn wait_for_request_capture_artifact_events(
    out_dir: &Path,
    timeout_duration: Duration,
) -> Result<Vec<SessionEvent>> {
    let deadline = std::time::Instant::now() + timeout_duration;

    loop {
        match available_llm_request_events_from_capture_artifacts(out_dir) {
            Ok(events) if !events.is_empty() => return Ok(events),
            Ok(_) if std::time::Instant::now() >= deadline => {
                return llm_request_events_from_capture_artifacts(out_dir);
            }
            Ok(_) => {}
            Err(error) if std::time::Instant::now() >= deadline => return Err(error),
            Err(_) => {}
        }

        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn token_usage_from_llm_api_call(
    data: &ah_core::expected_events_client::LlmApiCallData,
) -> Option<ah_rest_api_contract::types::TokenUsage> {
    // The ONE usage normaliser (EP14), shared with the usage record of the
    // same call (`ah_llm_usage::usage_event`): the capture already
    // read the input and output counts in the dialect its request path
    // names; the raw object fills every other typed field, cache reads and
    // writes included.
    let mut usage = ah_llm_usage::captured_token_usage(
        &data.raw_usage_json,
        data.input_tokens,
        data.output_tokens,
    )?;
    // The event is uploaded with the recording, and the hub's answers put it
    // inside other documents: one nested too deeply makes a whole answer
    // unreadable.
    usage.raw_provider_usage_json =
        usage.raw_provider_usage_json.map(ah_llm_usage::bound_usage_nesting);
    Some(usage)
}

/// Outbound Secret Shielding posture for the monitoring capability summary.
///
/// See `specs/AHR-Event-Fusion.md` and
/// `specs/Outbound-Secret-Shielding.md` → *Capability model*.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SecretShieldingPosture {
    /// Shielding disabled, or monitoring disabled so the proxy is not in path.
    Off,
    /// `on` mode forwarded a body it could not fully scan, or the pattern
    /// backstop was disabled.
    Degraded,
    /// Shielding active and every request scanned.
    Full,
}

impl SecretShieldingPosture {
    fn as_str(self) -> &'static str {
        match self {
            SecretShieldingPosture::Off => "off",
            SecretShieldingPosture::Degraded => "degraded",
            SecretShieldingPosture::Full => "full",
        }
    }
}

/// The session-end monitoring capability, when it must supersede the one the
/// recorder wrote at start; `None` when the start event still holds.
///
/// `claimed_capture` is what the start event claimed (a notification socket
/// was handed to the session). `capture_observed` is the evidence: the
/// recorder connected to that socket, which only a capture proxy binds, or at
/// least one LLM request event was recorded. A claim without evidence means
/// no capture wrapper ran: the proxy or its redirect shim was missing, or the
/// agent has no production capture route (amp). The superseding profile then
/// reports no request capture and, since no proxy was in the traffic path,
/// shielding `off`. With capture attached, a runtime shielding degrade turns
/// a `full` posture into `degraded`.
///
/// Returns `(capture_attached, secret_shielding)` for
/// [`monitoring_capabilities_value`]. See `specs/LLM-Request-Capture.md`
/// §"Monitoring Capability Model".
fn superseding_monitoring_capability(
    claimed_capture: bool,
    capture_observed: bool,
    initial_shielding: SecretShieldingPosture,
    shielding_degraded: bool,
) -> Option<(bool, SecretShieldingPosture)> {
    let capture_attached = claimed_capture && capture_observed;
    let shielding = if !capture_attached {
        SecretShieldingPosture::Off
    } else if initial_shielding == SecretShieldingPosture::Full && shielding_degraded {
        SecretShieldingPosture::Degraded
    } else {
        initial_shielding
    };
    (capture_attached != claimed_capture || shielding != initial_shielding)
        .then_some((capture_attached, shielding))
}

/// Compute the *initial* (session-start) shielding posture from configuration.
///
/// `off` when monitoring is disabled, the proxy is not in path, shielding is
/// `off`/unset; `degraded` when shielding is on but the pattern backstop is
/// disabled (a config-time degradation); else `full`. A runtime degrade (an
/// `on`-mode unscannable forward) is reflected by re-emitting the capability
/// event at session end when a `SecretShieldDegraded` event was observed.
fn initial_secret_shielding_posture(
    no_monitoring: bool,
    has_notification_socket: bool,
) -> SecretShieldingPosture {
    if no_monitoring || !has_notification_socket {
        return SecretShieldingPosture::Off;
    }
    let mode = std::env::var("AH_SECRET_SHIELD_MODE")
        .map(|m| m.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if mode.is_empty() || mode == "off" {
        return SecretShieldingPosture::Off;
    }
    // Shielding is `on`/`strict`. The pattern backstop defaults on; an explicit
    // `AH_SHIELD_PATTERNS=off` disables it, which the spec classifies as
    // `degraded`.
    let patterns_off = std::env::var("AH_SHIELD_PATTERNS")
        .map(|p| {
            let p = p.trim().to_ascii_lowercase();
            p == "off" || p == "false" || p == "0"
        })
        .unwrap_or(false);
    if patterns_off {
        SecretShieldingPosture::Degraded
    } else {
        SecretShieldingPosture::Full
    }
}

/// Build a `SessionEvent` carrying one Outbound Secret Shielding observability
/// record for AHR / the session events stream. The event is encoded as a
/// generic orchestration event keyed by `secret_shielded` / `secret_leak_blocked`
/// / `secret_shield_degraded`. The payload carries only the neutral placeholder
/// name, occurrence count, direction, and a non-sensitive reason — **never** the
/// real secret value.
fn session_event_from_shielding(
    data: ah_core::expected_events_client::ShieldingEventData,
) -> SessionEvent {
    use ah_core::expected_events_client::shielding_event_kinds as kinds;
    let (kind, mut payload): (&str, serde_json::Value) = match data.kind {
        kinds::LEAK_BLOCKED => (
            "secret_leak_blocked",
            serde_json::json!({
                "secret_name": String::from_utf8_lossy(&data.secret_name),
                "reason": String::from_utf8_lossy(&data.reason),
            }),
        ),
        kinds::DEGRADED => (
            "secret_shield_degraded",
            serde_json::json!({
                "reason": String::from_utf8_lossy(&data.reason),
            }),
        ),
        // SHIELDED (default).
        _ => (
            "secret_shielded",
            serde_json::json!({
                "secret_name": String::from_utf8_lossy(&data.secret_name),
                "occurrences": data.occurrences,
                "direction": data.direction_str(),
            }),
        ),
    };
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("event".to_string(), serde_json::json!(kind));
    }
    SessionEvent::Orchestration(ah_rest_api_contract::types::SessionOrchestrationEvent {
        kind: kind.as_bytes().to_vec(),
        target_session_id: (!data.session_id.is_empty()).then(|| data.session_id.clone()),
        description: Some(b"Outbound Secret Shielding event".to_vec()),
        payload: serde_json::to_vec(&payload).ok(),
        timestamp: data.received_at_ns / 1_000_000_000,
    })
}

/// The `LlmRequest` timestamp of a captured call, in seconds: when the
/// request STARTED, where the capture measured it, else when its response was
/// received. A provider refreshes a cached prefix when it processes the
/// prompt, so the prompt-cache warmth estimate anchors its lifetime at the
/// request's start (`specs/Inbox-Prioritization.md` § "Anchor"); the
/// response's arrival is later by the whole generation time.
fn llm_request_timestamp_secs(data: &ah_core::expected_events_client::LlmApiCallData) -> u64 {
    let at_ns = if data.request_started_at_ns > 0 {
        data.request_started_at_ns
    } else {
        data.received_at_ns
    };
    at_ns / 1_000_000_000
}

/// The AHR events of one request whose provider overload the proxy absorbed
/// (`specs/Halt-Discovery.md` § "Provider overload absorption";
/// `specs/Prevented-Halts-Metric.md`, "Rate-limit absorbed"): the
/// `ProxyRateLimitAbsorbed` prevented-halt event, then the
/// `ProxyRateLimitAbsorbedReason` that says whether the held answer was a
/// rate limit or an overload (Session-Analytics M7 D2). The reason is left
/// out when the capture did not send one (an older proxy, or an unknown
/// code): the metric then counts the hold as the rate limit it proves.
fn session_events_from_rate_limit_absorbed(
    data: &ah_core::expected_events_client::RateLimitAbsorbedData,
) -> Vec<SessionEvent> {
    use ah_core::expected_events_client::hold_reasons;
    let upstream_request_id = String::from_utf8_lossy(&data.upstream_request_id).into_owned();
    let timestamp = data.received_at_ns / 1_000_000_000;
    let reason = match data.reason {
        hold_reasons::RATE_LIMIT => Some(ah_rest_api_contract::ProxyHoldReason::RateLimit),
        hold_reasons::OVERLOAD => Some(ah_rest_api_contract::ProxyHoldReason::Overload),
        _ => None,
    };
    match reason {
        Some(reason) => SessionEvent::proxy_rate_limit_absorbed_pair(
            upstream_request_id,
            data.attempts,
            data.cumulative_wait_ms,
            reason,
            timestamp,
        ),
        None => vec![SessionEvent::proxy_rate_limit_absorbed(
            upstream_request_id,
            data.attempts,
            data.cumulative_wait_ms,
            timestamp,
        )],
    }
}

/// The AHR `ProxyOverloadHold` event of one held-overload-sequence notice
/// (HD-AREQ6, `specs/Halt-Discovery.md` § "Resuming after an overload the
/// proxy could not absorb"). An unknown phase or outcome, from a newer
/// proxy, is written as `unknown` rather than dropped. Its timestamp is the
/// proxy's, in milliseconds.
fn session_event_from_overload_hold(
    data: &ah_core::expected_events_client::OverloadHoldData,
) -> SessionEvent {
    use ah_core::expected_events_client::{overload_hold_outcomes, overload_hold_phases};
    let (phase, outcome) = match data.phase {
        overload_hold_phases::HANDED_OFF => {
            (ah_rest_api_contract::OVERLOAD_HOLD_PHASE_HANDED_OFF, "")
        }
        overload_hold_phases::FAILED => (ah_rest_api_contract::OVERLOAD_HOLD_PHASE_FAILED, ""),
        overload_hold_phases::ENDED => (
            ah_rest_api_contract::OVERLOAD_HOLD_PHASE_ENDED,
            match data.outcome {
                overload_hold_outcomes::ANSWERED => {
                    ah_rest_api_contract::OVERLOAD_HOLD_OUTCOME_ANSWERED
                }
                _ => "unknown",
            },
        ),
        _ => ("unknown", ""),
    };
    SessionEvent::ProxyOverloadHold(ah_rest_api_contract::SessionProxyOverloadHoldEvent {
        sequence_id: data.sequence_id.clone(),
        phase: phase.as_bytes().to_vec(),
        outcome: outcome.as_bytes().to_vec(),
        transport: data.transport_label().as_bytes().to_vec(),
        attempts: data.attempts,
        waited_ms: data.waited_ms,
        retry_after_secs: data.retry_after_secs,
        handoffs: data.handoffs,
        held_ms: data.held_ms(),
        timestamp: data.sent_at_ns / 1_000_000,
    })
}

/// The AHR spend event of one spend signal
/// (`specs/Spend-Circuit-Breakers.md` §"Boundary 1"): `SpendWarning` for a
/// soft threshold (`kind == 0`) and `BudgetCircuitBreakerTripped` for a hard
/// one (`kind == 1`), which the server answers by pausing the session
/// (§"Graceful Pause"). An unknown kind, from a newer proxy, writes nothing.
fn session_event_from_spend_signal(
    data: &ah_core::expected_events_client::SpendSignalData,
) -> Option<SessionEvent> {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    match data.kind {
        0 => Some(SessionEvent::SpendWarning(
            ah_rest_api_contract::SessionSpendWarningEvent {
                scope: data.scope.clone(),
                window: data.window.clone(),
                unit: data.unit.clone(),
                limit: data.limit,
                spent: data.spent,
                soft_warn_percent: data.soft_warn_percent,
                // Milliseconds, like every other session-lifecycle event, so
                // the history keeps the warning in its place
                // (`specs/Spend-Circuit-Breakers.md` § "`SessionStatus::PausedByBudget`", round E).
                timestamp: data.recorded_at_ms,
            },
        )),
        1 => Some(SessionEvent::BudgetCircuitBreakerTripped(
            ah_rest_api_contract::SessionBudgetCircuitBreakerTrippedEvent::new(
                &text(&data.scope),
                &text(&data.window),
                &text(&data.unit),
                data.limit,
                data.spent,
                data.hard_limit_percent,
                data.recorded_at_ms,
            ),
        )),
        _ => None,
    }
}

/// Keeps one `BudgetCircuitBreakerTripped` per tripped ceiling and window
/// epoch in a session's recording (`specs/Spend-Circuit-Breakers.md`
/// § "`SessionStatus::PausedByBudget`").
///
/// While the session is paused, every retry its agent makes is refused by the
/// turn gate, and every refusal raises the breaker signal again. Only the
/// first is a pause: the others would append the same trip to the timeline
/// and hand the server's coordinator the same pause once per retry. The key
/// is the ceiling (scope, window, unit and the limit in force, which an
/// approval raises) and the start of the window the trip fell in, so a trip
/// after an approval, or in the next calendar window, is written. Other
/// events pass.
#[derive(Debug, Default)]
struct BudgetTripDedupe {
    written: std::collections::HashSet<String>,
}

impl BudgetTripDedupe {
    /// Whether `event` is to be written: `false` for a trip already written.
    fn admits(&mut self, event: &SessionEvent) -> bool {
        let SessionEvent::BudgetCircuitBreakerTripped(trip) = event else {
            return true;
        };
        let pause = trip.budget_pause();
        let window_start = ah_domain_types::spend::SpendWindowKind::parse(&pause.window)
            .map_or(0, |window| {
                window.window_start_ms(i64::try_from(pause.tripped_at_ms).unwrap_or(i64::MAX))
            });
        self.written.insert(format!(
            "{}|{}|{}|{}|{}",
            pause.scope, pause.window, pause.unit, window_start, pause.limit_value
        ))
    }
}

/// The Class 1 publisher a session-silence incident is delivered through,
/// wrapped so it can ride on [`RecordArgs`] beside the anti-halting setup.
///
/// The publisher itself is built by the launcher (`ah-cli`), which is the
/// layer that knows the session's notification database and its tenant. The
/// newtype exists because `RecordArgs` is `Debug` and the trait object's own
/// `Debug` says nothing useful about a publisher.
#[derive(Clone)]
pub struct ProxySilenceNotifierHandle(Arc<dyn ah_notification_routing::ProxySilenceNotifier>);

impl ProxySilenceNotifierHandle {
    /// Wrap `notifier` for the trip through [`RecordArgs`].
    #[must_use]
    pub fn new(notifier: Arc<dyn ah_notification_routing::ProxySilenceNotifier>) -> Self {
        Self(notifier)
    }

    /// The publisher itself.
    #[must_use]
    pub fn notifier(&self) -> Arc<dyn ah_notification_routing::ProxySilenceNotifier> {
        Arc::clone(&self.0)
    }
}

impl std::fmt::Debug for ProxySilenceNotifierHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProxySilenceNotifierHandle(..)")
    }
}

/// Why this recording counts as unattended for the `turn_ended` silence rule
/// (`specs/Halt-Discovery.md` § "Session silence detection": "one started
/// with a task or `/goal` … or one marked non-interactive"). `None` when a
/// person is expected to be watching it.
fn unattended_session_reason(args: &RecordArgs) -> Option<&'static str> {
    // The launcher said so outright: a REST, dashboard, fleet or
    // `ah task --non-interactive` launch
    // ([`RecordArgs::unattended_launch`]). This is the only signal those
    // launches give the recorder — their `--non-interactive` configures the
    // inner `ah agent start`, not this process — so without it the
    // `turn_ended` class would be unreachable in production.
    if args.unattended_launch {
        return Some("the launch was non-interactive");
    }
    // `recorded_session_non_interactive` folds in `--non-interactive` on
    // this recorder and the CI-environment half of "marked
    // non-interactive".
    if recorded_session_non_interactive(args.non_interactive) {
        return Some("the session is non-interactive");
    }
    // "One started with a task": what the direct launchers
    // (`ah claude <prompt>`, `ah codex <prompt>`, `ah session new`) leave
    // behind, through `ah_cli::agent_launchers::recording_task_prompt`.
    args.task_prompt
        .as_deref()
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
        .map(|_| "the session was started with a task")
}

/// What the recorder does with the proxy's session-silence notifications
/// (HD-AREQ2, `specs/Halt-Discovery.md` § "Session silence detection").
///
/// The proxy classifies the silence — it is the only party that sees the
/// session's LLM exchanges — and the recorder decides the two things only it
/// can, because the notification socket is one-way and these facts live here:
///
/// - **The attended/unattended rule.** `turn_ended` is a halt only in an
///   unattended session (one started with a task, or marked
///   non-interactive), and it is never a halt when a human has typed into
///   the session since that turn ended. The recorder owns the session's
///   input stream ([`write_operator_input`]) and its launch arguments.
/// - **Linking to a known incident.** When the Anti-Halting Monitor already
///   has an open stall incident, the silence is almost certainly that hang
///   seen from the proxy's side: the incident links to it rather than
///   raising a second alarm for one condition.
///
/// One incident is recorded per silent period: the proxy's `opened`
/// notification and the `closed` one that follows new traffic share an id,
/// and a period the rule suppressed emits neither.
#[derive(Debug)]
struct RecorderSilencePolicy {
    /// When a human last typed into this session, ns since the Unix epoch;
    /// 0 when none has. Stamped at [`write_operator_input`].
    attended_at_ns: Arc<AtomicU64>,
    /// Why this session counts as unattended, or `None` when a person is
    /// expected to be watching it.
    unattended: Option<&'static str>,
    /// The Anti-Halting Monitor's open stall incidents, empty when no
    /// monitor runs.
    open_incidents: ah_agents::OpenStallIncidents,
    /// The incidents whose `opened` event was recorded, and whether that one
    /// was also published on the notification channel (a linked incident is
    /// recorded but not published). Only a recorded period gets a `closed`
    /// event, and only a published one is retracted.
    raised: std::collections::HashMap<Vec<u8>, bool>,
    /// The session's overload-resume rule: an open episode or held sequence
    /// that explains a silence is linked like an open stall (H7 D6).
    overload_resume: ah_recorder::overload_resume::OverloadResumeMonitor,
}

/// Whether an open Anti-Halting Monitor stall incident can explain a silence
/// of this class.
///
/// The monitor watches **commands the agent runs**. A stall it has concluded
/// says "a command of this session stopped making progress", so it explains
/// the silence only where the silence itself means the agent is inside a
/// command: `awaiting_tool`. In every other class the agent is not running
/// the stalled command — it is waiting on the provider
/// (`awaiting_upstream`), it gave up after an error (`error_returned`), or
/// it ended its turn (`turn_ended`) — and an unrelated stuck `npm install`
/// must not explain any of them.
///
/// This matters because a linked incident **publishes nothing**
/// ([`SilenceChannelAction::Silent`]): linking too eagerly turns the spec's
/// "link instead of raising a second alarm" into a silent swallowing of
/// alarms that nothing else would raise. Defaulting to publish is the safe
/// direction.
fn open_stall_explains(class: u8) -> bool {
    class == ah_core::expected_events_client::silence_classes::AWAITING_TOOL
}

/// What the recorder decided to do with one silence notification.
#[derive(Debug)]
struct RecordedSilence {
    /// The AHR event. Always written: the AHR record of a silent period is
    /// the evidence the investigator reads, linked incident or not.
    event: SessionEvent,
    /// The incident id, for the notification channel's coalescing key.
    incident_id: String,
    /// What to do on the notification channel.
    channel: SilenceChannelAction,
    /// Whether this incident asks for an investigating session (HD-AREQ3):
    /// the proxy carried `on_silence = "investigate"` and this is a period
    /// the rule did not suppress.
    ///
    /// A **linked** incident asks for one too, although it publishes
    /// nothing: the monitor's open incident says a command stalled, not why
    /// the session stopped, and that is the question the investigation
    /// answers. What linking suppresses is a second alarm, not the
    /// investigation.
    investigate: bool,
    /// The silence class, in the spelling the AHR event uses.
    class: &'static str,
    /// The `interventionId` of the open Anti-Halting Monitor incident this
    /// silence was linked to, empty when none explains it.
    linked_intervention_id: String,
}

/// The notification-channel half of a [`RecordedSilence`].
#[derive(Debug, PartialEq, Eq)]
enum SilenceChannelAction {
    /// Raise the incident.
    Publish(ah_notification_routing::ProxySilence),
    /// New traffic ended a period that had been raised.
    Withdraw,
    /// Say nothing. Either an open Anti-Halting Monitor incident already
    /// explains this silence — the AHR event links to it, and a second queue
    /// line for one condition is the "second alarm" `specs/Halt-Discovery.md`
    /// § "Session silence detection" says not to raise — or the period being
    /// closed never raised one.
    Silent,
}

impl RecorderSilencePolicy {
    /// A policy for a session that is unattended for `unattended` (`None`:
    /// a person is expected to be watching).
    fn new(
        attended_at_ns: Arc<AtomicU64>,
        unattended: Option<&'static str>,
        open_incidents: ah_agents::OpenStallIncidents,
    ) -> Self {
        Self {
            attended_at_ns,
            unattended,
            open_incidents,
            raised: std::collections::HashMap::new(),
            overload_resume: Default::default(),
        }
    }

    /// Link silences to `rule`'s open episode or held sequence.
    fn with_overload_resume(
        mut self,
        rule: ah_recorder::overload_resume::OverloadResumeMonitor,
    ) -> Self {
        self.overload_resume = rule;
        self
    }

    /// Whether a human typed into the session after `at_ns`.
    ///
    /// `at_ns == 0` means the proxy saw no finished exchange, so there is no
    /// turn end to have typed after.
    fn human_typed_after(&self, at_ns: u64) -> bool {
        at_ns > 0 && self.attended_at_ns.load(Ordering::Acquire) > at_ns
    }

    /// Whether a human typed into the session after its last turn ended,
    /// **in this process's clock**.
    ///
    /// The two instants are measured by different processes: the turn end by
    /// the proxy, a human's keystroke here. Both are Unix-epoch nanoseconds
    /// and directly comparable while the proxy runs on this host, which is
    /// the local launch. A **remote** proxy (`llm-api-proxy` on another
    /// machine) has its own clock, and comparing across it would make the
    /// rule wrong by whatever the two differ by.
    ///
    /// So the proxy's two stamps are used as the *interval* between them —
    /// `received_at_ns - last_exchange_ended_at_ns`, how long ago the turn
    /// ended when the notification was sent, which is a single clock's
    /// measurement and carries no offset — and that interval is anchored to
    /// this process's clock at the moment the notification is handled. The
    /// residual error is the delivery latency (sub-millisecond on a socket)
    /// plus relative drift over one silent period, neither of which can
    /// reorder a keystroke against a turn end that are minutes apart.
    fn human_typed_after_turn_end(
        &self,
        data: &ah_core::expected_events_client::ProxySilenceData,
    ) -> bool {
        let ended = data.last_exchange_ended_at_ns;
        if ended == 0 {
            // No exchange has finished, so there is no turn end to have
            // typed after.
            return false;
        }
        let Some(since_turn_end) = data.received_at_ns.checked_sub(ended) else {
            // The proxy's own stamps disagree: fall back to the direct
            // comparison, which is right whenever the two share a host.
            return self.human_typed_after(ended);
        };
        let ended_here = ah_recorder::now_ns().saturating_sub(since_turn_end);
        self.human_typed_after(ended_here)
    }

    /// What to record for one silence notification, or `None` when the
    /// attended/unattended rule says this is not a halt.
    fn decide(
        &mut self,
        data: &ah_core::expected_events_client::ProxySilenceData,
    ) -> Option<RecordedSilence> {
        use ah_core::expected_events_client::{silence_classes, silence_states};
        let class = match data.class {
            silence_classes::AWAITING_UPSTREAM => "awaiting_upstream",
            silence_classes::AWAITING_TOOL => "awaiting_tool",
            silence_classes::ERROR_RETURNED => "error_returned",
            silence_classes::TURN_ENDED => "turn_ended",
            // A class a newer proxy knows and this recorder does not: say
            // nothing rather than record something it cannot name.
            _ => return None,
        };
        let incident_id = String::from_utf8_lossy(&data.incident_id).into_owned();
        let timestamp = data.received_at_ns / 1_000_000_000;
        let attended = self.human_typed_after_turn_end(data);
        match data.state {
            silence_states::OPENED => {
                if data.class == silence_classes::TURN_ENDED {
                    // "It is not a halt when a human has typed into the
                    // session after that turn ended" — unconditionally: the
                    // agent is waiting for a person who is right there.
                    if attended {
                        tracing::debug!(
                            component = "ah-tui",
                            operation = "proxy_silence",
                            incident_id = %incident_id,
                            "a human typed into this session after its turn ended, so waiting \
                             for input is not a halt"
                        );
                        return None;
                    }
                    // `unattended_only`: and, when it is set, only an
                    // unattended session's wait is a halt at all.
                    if data.unattended_only && self.unattended.is_none() {
                        // Said at `info`, once per suppressed incident,
                        // because this is the arm a misconfigured launch
                        // disappears into. A session is unattended to this
                        // recorder only if `ah agent record` itself was
                        // given `--non-interactive`, a CI variable is set,
                        // or the launcher passed `--task-prompt`. A REST- or
                        // fleet-launched session gets `--non-interactive` on
                        // the *inner* `ah agent start`, not on the recorder
                        // (`ah_core::agent_executor` appends it after the
                        // `--`), so such a session looks attended here and
                        // its `turn_ended` silences are suppressed.
                        tracing::info!(
                            component = "ah-tui",
                            operation = "proxy_silence",
                            incident_id = %incident_id,
                            "the session ended its turn and has gone silent, but nothing marks \
                             it unattended, and [anti_halting.proxy_silence] unattended_only is \
                             set: no incident is raised"
                        );
                        return None;
                    }
                }
                // "an open incident **that explains the silence**"
                // (`specs/Halt-Discovery.md` § "Session silence detection"),
                // not merely any open incident.
                let linked =
                    self.open_incidents.latest().filter(|_| open_stall_explains(data.class));
                if let Some(open) = &linked {
                    tracing::debug!(
                        component = "ah-tui",
                        operation = "proxy_silence",
                        incident_id = %incident_id,
                        intervention_id = %open.intervention_id,
                        stall_type = %open.stall_type,
                        "a session silence is linked to an open anti-halting incident"
                    );
                }
                // Else the overload the session is held or stopped on
                // (`OverloadResumeTracker::silence_link`), prefixed by kind,
                // on the recorder's clock, as the tracker keeps the hold.
                let at_ms = overload_resume_driver::now_ms();
                let linked_id =
                    linked.as_ref().map(|open| open.intervention_id.clone()).or_else(|| {
                        self.overload_resume.with_tracker(|rule| rule.silence_link(class, at_ms))
                    });
                let linked = linked_id.is_some();
                let linked_id = linked_id.unwrap_or_default();
                let detail = String::from_utf8_lossy(&data.detail).into_owned();
                // Linked: the monitor's own `stall.concluded` already told the
                // reader what is wrong, so this is recorded with the link and
                // raises nothing of its own.
                let channel = match linked {
                    true => SilenceChannelAction::Silent,
                    false => SilenceChannelAction::Publish(ah_notification_routing::ProxySilence {
                        incident_id: incident_id.clone(),
                        class: class.to_string(),
                        silent: Duration::from_millis(data.silent_ms),
                        detail: detail.clone(),
                    }),
                };
                self.raised.insert(
                    data.incident_id.clone(),
                    channel != SilenceChannelAction::Silent,
                );
                Some(RecordedSilence {
                    // HD-AREQ3. The proxy carried the floored `on_silence`
                    // with the incident, so the decision to investigate was
                    // made (and clamped) by the launcher before this
                    // process saw it. Only an `opened` period that reached
                    // here asks for one: a suppressed period returned above.
                    investigate: data.on_silence
                        == ah_core::expected_events_client::silence_actions::INVESTIGATE,
                    class,
                    linked_intervention_id: linked_id.clone(),
                    event: SessionEvent::proxy_silence(
                        incident_id.clone(),
                        ah_rest_api_contract::PROXY_SILENCE_STATE_OPENED,
                        class,
                        String::from_utf8_lossy(&data.exchange_id).into_owned(),
                        detail,
                        linked_id,
                        data.silent_ms,
                        data.threshold_ms,
                        self.unattended.is_some() && !attended,
                        timestamp,
                    ),
                    channel,
                    incident_id,
                })
            }
            silence_states::CLOSED => {
                // Only an incident this recorder raised is closed: a period
                // the rule suppressed left nothing standing to close.
                let published = self.raised.remove(&data.incident_id)?;
                Some(RecordedSilence {
                    // A period that ended starts nothing: the session is
                    // talking again, and there is no halt left to explain.
                    investigate: false,
                    class,
                    linked_intervention_id: String::new(),
                    event: SessionEvent::proxy_silence(
                        incident_id.clone(),
                        ah_rest_api_contract::PROXY_SILENCE_STATE_CLOSED,
                        class,
                        String::from_utf8_lossy(&data.exchange_id).into_owned(),
                        String::from_utf8_lossy(&data.detail).into_owned(),
                        String::new(),
                        data.silent_ms,
                        data.threshold_ms,
                        self.unattended.is_some() && !attended,
                        timestamp,
                    ),
                    incident_id,
                    channel: match published {
                        true => SilenceChannelAction::Withdraw,
                        false => SilenceChannelAction::Silent,
                    },
                })
            }
            _ => None,
        }
    }
}

/// `[anti_halting.proxy_silence.investigator]` as the launcher passed it, or
/// the spec's defaults when it passed nothing or something unreadable
/// (HD-AREQ3).
///
/// Unreadable rather than refused: a silence worth investigating is not
/// worth declining to record over a configuration key, and the defaults
/// investigate and file no issue, which is the conservative half of what
/// the key chooses.
fn investigator_settings_from(
    json: Option<&str>,
) -> ah_command_trace_server::anti_halting::InvestigatorSettings {
    let Some(json) = json.map(str::trim).filter(|json| !json.is_empty()) else {
        return Default::default();
    };
    serde_json::from_str(json).unwrap_or_else(|error| {
        warn!(
            %error,
            "Could not read [anti_halting.proxy_silence.investigator]; its defaults are used"
        );
        Default::default()
    })
}

/// The most characters of a substituted verdict's reason that are logged.
///
/// The reason can quote the agent's own refused value, and nothing else
/// bounds its length: the value never reaches a recorded event, so the log
/// line is the only place it appears, and an unbounded one is a log flood a
/// runaway agent produces as easily as a hostile one.
const MAX_SUBSTITUTION_REASON_CHARS: usize = 512;

/// Start the investigating session a silence incident asks for, and record
/// its verdict when it ends (HD-AREQ3/HD-AREQ4, `specs/Halt-Discovery.md` §
/// "Investigation of silent sessions").
///
/// Detached: the recorder's job is the session it is recording, and an
/// investigation that takes its whole budget must not hold up the
/// notification listener for a session that is, by construction, still
/// running. The per-session budget is taken **inside** the task and
/// released when it ends, so `max_concurrent` counts investigations that
/// are actually running rather than ones that were queued.
///
/// An incident the budget refuses is logged and recorded as the incident it
/// already is: a silence nobody investigated is still a silence the reader
/// was told about.
fn spawn_silence_investigation(
    budget: Arc<tokio::sync::Mutex<crate::silence_investigation::SilenceInvestigations>>,
    brief: crate::silence_investigation::InvestigationBrief,
    events: mpsc::UnboundedSender<SessionEvent>,
    notifier: Option<Arc<dyn ah_notification_routing::ProxySilenceNotifier>>,
) {
    tokio::spawn(async move {
        // HD-AREQ9: the task, with the operator's prompt file read now, so
        // an edited file reaches this running session. Read before the
        // budget admits anything — a file that cannot be used starts no
        // investigation, and must not hold a cooldown for one that never ran
        // — and off the async workers and outside the budget's lock, so a
        // slow filesystem cannot hold up the `finished()` of investigations
        // that are already running.
        let configured = budget.lock().await.settings().clone();
        let task_brief = brief.clone();
        let task = tokio::task::spawn_blocking(move || {
            crate::silence_investigation::investigation_task(&task_brief, &configured)
        })
        .await
        .unwrap_or_else(|error| Err(format!("the prompt file's reader failed: {error}")));
        let prompt = match task {
            Ok(prompt) => prompt,
            Err(reason) => {
                warn!(
                    component = "ah-tui",
                    operation = "silence_investigation",
                    incident_id = %brief.incident_id,
                    "a silent session is not investigated: {reason}; the incident stays notified"
                );
                return;
            }
        };
        let settings = {
            let mut budget = budget.lock().await;
            if let Err(refused) = budget.admit(std::time::Instant::now()) {
                info!(
                    component = "ah-tui",
                    operation = "silence_investigation",
                    incident_id = %brief.incident_id,
                    "a silent session is not investigated: {refused}"
                );
                return;
            }
            budget.settings().clone()
        };
        let Some(scratch) = crate::silence_investigation::investigation_scratch_dir(
            &brief.session_id,
            &brief.incident_id,
        ) else {
            warn!(
                component = "ah-tui",
                operation = "silence_investigation",
                incident_id = %brief.incident_id,
                "no runtime-state directory for this session's investigation; nothing is started"
            );
            budget.lock().await.finished();
            return;
        };
        // This build, not whatever `ah` the stalled session's PATH names.
        let ah_bin = match std::env::current_exe() {
            Ok(path) => path,
            Err(error) => {
                warn!(
                    component = "ah-tui",
                    operation = "silence_investigation",
                    %error,
                    "cannot resolve this executable, so no investigation can be launched"
                );
                budget.lock().await.finished();
                return;
            }
        };

        info!(
            component = "ah-tui",
            operation = "silence_investigation",
            incident_id = %brief.incident_id,
            agent = %settings.agent,
            scratch = %scratch.display(),
            "investigating a silent session"
        );
        let outcome =
            crate::silence_investigation::run_investigation(&ah_bin, &settings, &scratch, &prompt)
                .await;
        // The slot is released as soon as the investigation ends, before
        // its verdict is recorded: `max_concurrent` counts investigations
        // that are running, not bookkeeping that follows one.
        budget.lock().await.finished();

        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                warn!(
                    component = "ah-tui",
                    operation = "silence_investigation",
                    incident_id = %brief.incident_id,
                    %error,
                    "could not prepare the investigation's scratch directory"
                );
                return;
            }
        };
        if let Some(substituted) = &outcome.substituted {
            // Truncated and `Debug`-escaped. On a validation failure this
            // reason quotes the agent's own value: `{:?}` escapes control
            // characters so it cannot drive the reader's terminal, and the
            // truncation keeps a runaway agent from flooding the log of the
            // session it was investigating. The full value is never recorded
            // anywhere else, which is the point of refusing it.
            // By `char`, not by byte: a byte slice could land mid-character
            // and `str::get` would then quietly hand back the whole value,
            // which is the opposite of a bound.
            let reason: String = substituted.chars().take(MAX_SUBSTITUTION_REASON_CHARS).collect();
            warn!(
                component = "ah-tui",
                operation = "silence_investigation",
                incident_id = %brief.incident_id,
                reason = ?reason,
                truncated = reason.len() < substituted.len(),
                "the investigation reached no usable verdict, so the incident is recorded as \
                 inconclusive"
            );
        }

        let verdict = &outcome.verdict;
        let _ = events.send(SessionEvent::investigation_verdict(
            brief.incident_id.clone(),
            verdict.verdict.clone(),
            verdict.mechanism.clone(),
            verdict.detector.clone(),
            verdict.missing_evidence.clone(),
            verdict.issue.clone(),
            verdict.session.clone(),
            u64::try_from(outcome.duration.as_millis()).unwrap_or(u64::MAX),
            ah_recorder::now_ns() / 1_000_000_000,
        ));
        if let Some(notifier) = notifier {
            if let Err(error) = notifier
                .publish_verdict(&ah_notification_routing::InvestigationVerdict {
                    incident_id: brief.incident_id.clone(),
                    verdict: verdict.verdict.clone(),
                    mechanism: verdict.mechanism.clone(),
                    detector: verdict.detector.clone(),
                    missing_evidence: verdict.missing_evidence.clone(),
                })
                .await
            {
                warn!(
                    incident_id = %brief.incident_id,
                    %error,
                    "Could not deliver a silence investigation's verdict on the notification \
                     channel"
                );
            }
        }
    });
}

/// What the recorder does with the proxy's LLM traffic notifications
/// (HD-AREQ5, `specs/Halt-Discovery.md` § "LLM traffic capture in AHR").
///
/// The proxy decides whether traffic is captured and redacts it before it
/// sends it. The recorder is the last process before the AHR file, and the
/// only one that lives for the whole recorded session, so it holds the
/// properties that must hold whatever the proxy did:
///
/// - **No traffic of a third-party-grant session is written.** The proxy
///   refuses the capture under a grant; a recorder that nevertheless receives
///   traffic in such a session (a mis-launched or older proxy) drops it.
/// - **Credential material is redacted** by the same detectors again, as
///   defence in depth: a second pass over already-redacted text changes
///   nothing (`ah_credentials::traffic_redaction` is idempotent).
/// - **The size cap is the session's.** The proxy enforces
///   `llm-traffic-max-bytes` over its own lifetime; a proxy that restarts
///   within the session starts counting again. The recorder charges every
///   exchange against one session ledger with the size and cap each chunk
///   carries, drops whole exchanges past the cap, and writes exactly one
///   `LlmTrafficCapReached` for the session.
#[derive(Debug, Clone)]
struct RecorderLlmTrafficPolicy {
    third_party_grant: bool,
    redactor: ah_credentials::traffic_redaction::TrafficRedactor,
    ledger: SessionTrafficLedger,
}

/// The recorder's per-session account of captured LLM traffic.
#[derive(Debug, Clone, Default)]
struct SessionTrafficLedger {
    /// Bytes of the exchanges written so far.
    captured_bytes: u64,
    /// The capture stopped: nothing more is written.
    cap_reached: bool,
    /// Exchanges admitted under the cap, whose remaining chunks are written.
    admitted: std::collections::HashSet<Vec<u8>>,
}

impl RecorderLlmTrafficPolicy {
    fn new(third_party_grant: bool) -> Self {
        Self {
            third_party_grant,
            redactor: ah_credentials::traffic_redaction::TrafficRedactor::new(),
            ledger: SessionTrafficLedger::default(),
        }
    }

    fn from_env() -> Self {
        Self::new(
            ah_config_types::session_trust::third_party_grant_presence_from_env()
                == ah_config_types::session_trust::ThirdPartyGrantPresence::Present,
        )
    }

    /// The AHR event for one traffic notification, or `None` when it must not
    /// be written.
    fn session_event(
        &mut self,
        data: &ah_core::expected_events_client::LlmTrafficData,
    ) -> Option<SessionEvent> {
        use ah_core::expected_events_client::llm_traffic_kinds as kinds;
        if self.third_party_grant {
            warn!(
                "Dropping LLM traffic from the notification socket: this session runs under a \
                 third-party grant, which must not store it (ahr_raw_body_capture_forbidden)"
            );
            return None;
        }
        let timestamp = data.received_at_ns / 1_000_000_000;
        let part = match data.kind {
            kinds::REQUEST => ah_rest_api_contract::LLM_TRAFFIC_PART_REQUEST,
            kinds::RESPONSE => ah_rest_api_contract::LLM_TRAFFIC_PART_RESPONSE,
            // The proxy reached the cap over its own lifetime: the session's
            // capture stops, and the notice is written once.
            kinds::CAP_REACHED => {
                return self.reach_cap(data.max_bytes, &data.exchange_id, timestamp);
            }
            other => {
                warn!(
                    kind = other,
                    "Ignoring LLM traffic notification of an unknown kind"
                );
                return None;
            }
        };
        if self.ledger.cap_reached {
            return None;
        }
        if !self.ledger.admitted.contains(&data.exchange_id) {
            // The first chunk of an exchange charges the whole exchange
            // against the session cap. A proxy that reports no cap (zero) is
            // bounded by its own count alone.
            let charged = self.ledger.captured_bytes.checked_add(data.exchange_bytes);
            let fits = data.max_bytes == 0 || charged.is_some_and(|total| total <= data.max_bytes);
            if !fits {
                return self.reach_cap(data.max_bytes, &data.exchange_id, timestamp);
            }
            self.ledger.captured_bytes = charged.unwrap_or(u64::MAX);
            self.ledger.admitted.insert(data.exchange_id.clone());
        }
        let redact = |bytes: &[u8]| {
            self.redactor.redact_body(&String::from_utf8_lossy(bytes)).text.into_bytes()
        };
        Some(SessionEvent::LlmTraffic(
            ah_rest_api_contract::SessionLlmTrafficEvent {
                exchange_id: data.exchange_id.clone(),
                part: part.as_bytes().to_vec(),
                chunk_index: data.chunk_index,
                chunk_count: data.chunk_count,
                head: redact(&data.head_json),
                body: redact(&data.body),
                timestamp,
            },
        ))
    }

    /// Stop the session's capture; the notice the first time only.
    fn reach_cap(
        &mut self,
        max_bytes: u64,
        dropped_exchange_id: &[u8],
        timestamp: u64,
    ) -> Option<SessionEvent> {
        if std::mem::replace(&mut self.ledger.cap_reached, true) {
            return None;
        }
        Some(SessionEvent::LlmTrafficCapReached(
            ah_rest_api_contract::SessionLlmTrafficCapReachedEvent {
                captured_bytes: self.ledger.captured_bytes,
                max_bytes,
                dropped_exchange_id: dropped_exchange_id.to_vec(),
                timestamp,
            },
        ))
    }
}

/// The AHR `LlmRequest` for one captured LLM API call.
///
/// `recorder_session_id` is the session this recorder is recording. EP14
/// attribution: a capture launched for a named session carries it already; one
/// that was not (an older proxy, or the capture-artifact fallback) is stamped
/// with the recorder's own, because every request this recorder receives was
/// made by the process tree it records.
fn session_event_from_llm_api_call(
    data: ah_core::expected_events_client::LlmApiCallData,
    recorder_session_id: Option<&str>,
) -> SessionEvent {
    let usage = token_usage_from_llm_api_call(&data);
    let timestamp = llm_request_timestamp_secs(&data);
    let non_empty = |bytes: &[u8]| (!bytes.is_empty()).then(|| bytes.to_vec());
    let session_id = non_empty(&data.session_id)
        .or_else(|| recorder_session_id.map(|id| id.as_bytes().to_vec()));
    // Tied to the conversation when the capture attributed it to anything at
    // all; before EP14 the session field always held the provider host, so a
    // capture with a host and no session keeps reading as tied.
    let is_session_tied = session_id.is_some() || !data.provider_host.is_empty();
    SessionEvent::LlmRequest(ah_rest_api_contract::types::SessionLlmRequestEvent {
        model: data.model,
        message_count: data.message_count,
        response_summary: data.response_summary,
        has_tool_calls: data.has_tool_calls,
        usage: usage.map(std::sync::Arc::new),
        // Carry the per-request serving credentials account through to the
        // captured event so the platform-analytics layer can attribute the
        // served tokens (and equivalent API-rate cost) to the account. Empty →
        // None (unattributed).
        serving_credential_account: non_empty(&data.serving_credential_account),
        is_session_tied,
        timestamp,
        capture: Some(std::sync::Arc::new(
            ah_rest_api_contract::types::SessionLlmRequestCapture {
                session_id,
                task_id: non_empty(&data.task_id),
                provider_host: non_empty(&data.provider_host),
                cache_observation: non_empty(&data.cache_observation_json),
                exchange_id: non_empty(&data.exchange_id),
            },
        )),
    })
}

/// The usage record (`specs/LLM-Request-Capture.md` LRC-AREQ1) of one LLM
/// API call the device's own capture (local MITM or explicit proxy) read,
/// attributed like its `LlmRequest` ([`session_event_from_llm_api_call`]).
fn usage_event_from_llm_api_call(
    data: &ah_core::expected_events_client::LlmApiCallData,
    recorder_session_id: Option<&str>,
) -> SessionEvent {
    let session_id = if data.session_id.is_empty() {
        recorder_session_id.map(str::as_bytes).unwrap_or_default()
    } else {
        &data.session_id
    };
    SessionEvent::LlmUsage(ah_llm_usage::usage_event(
        &ah_llm_usage::CapturedUsage {
            request_id: &data.usage_facts.request_id,
            role: &data.usage_facts.role,
            model: &data.model,
            raw_usage_json: &data.raw_usage_json,
            input_tokens: data.input_tokens,
            output_tokens: data.output_tokens,
            estimated: data.usage_facts.estimated,
            account: &data.serving_credential_account,
            window_headers_json: &data.usage_facts.window_headers_json,
            session_id,
            provider_host: &data.provider_host,
            started_at_ns: data.request_started_at_ns,
            completed_at_ns: data.received_at_ns,
            first_usage_at_ns: data.usage_facts.first_usage_at_ns,
            // The SSZ call carries no window (LRC-AREQ1 is JSON-only): the price table stands in.
            context_window_tokens: None,
        },
        ah_llm_usage::UsageSource::LocalProxy,
    ))
}

/// The log target of the live view's usage-ledger line ("live view counted
/// a usage record", LRC-AREQ1).
pub const LIVE_USAGE_LOG_TARGET: &str = "ah::live_usage";

/// Log what the live view's usage ledger counted ("live view counted a usage
/// record", LRC-AREQ1), after `ledger` took a record of `source`: a record at
/// info (the remote-proxy e2e reads these lines); a gap marker at info only
/// when it is the session's first, which turns its figures partial, and at
/// debug after that, so markers that keep arriving with no new record cannot
/// flood the log (issues/2026-12-16-live-usage-gap-floods-the-cli-log.org).
fn log_counted_usage(
    request_id: &str,
    role: &str,
    source: &str,
    ledger: &ah_llm_usage::UsageLedger,
) {
    macro_rules! counted {
        ($level:ident) => {
            tracing::$level!(
                target: LIVE_USAGE_LOG_TARGET,
                %request_id,
                %role,
                %source,
                counted = ledger.len(),
                partial = ledger.figures_partial(),
                estimated = ledger.figures_estimated(),
                "live view counted a usage record"
            )
        };
    }
    if source == ah_rest_api_contract::LLM_USAGE_SOURCE_GAP && ledger.gaps() > 1 {
        counted!(debug);
    } else {
        counted!(info);
    }
}

#[cfg(test)]
mod live_usage_log_tests;

// The hub's usage feed and the passthrough recorder's live usage feed
// (LRC-AREQ1) live in `record/remote_usage_feed.rs`.
mod remote_usage_feed;
use self::remote_usage_feed::*;

// Where a notification-listener event goes besides the recording, and the
// post-record viewer's recorded events and feed
// (`specs/Session-Viewer-Status-Bar.md` § "Open analytics in the recorder
// and the viewers").
mod listener_route;
use self::listener_route::*;
mod post_record_feed;
pub use self::post_record_feed::{post_record_viewer_feed, recorded_session_events};

/// Write one usage record the live usage feed passed on to the recording,
/// and send it to the live view and the daemon (LRC-AREQ1).
fn write_usage_record(
    session: &RecordingSession,
    sinks: &mut impl SessionEventSink,
    event: &SessionEvent,
    event_idx: &mut u32,
) {
    match record_listener_event(session, sinks, event, *event_idx) {
        Ok(()) => *event_idx = event_idx.saturating_add(1),
        Err(error) => warn!(%error, "Failed to write a usage record to AHR"),
    }
}

/// The usage record of one Claude Code transcript entry the recorder's
/// session watcher read (LRC-AREQ1's fallback), when it carries one; a
/// sub-agent's transcript makes it a sub-agent's request.
fn transcript_usage_record(
    event: &ah_agents::SessionFileEvent,
    session_id: Option<&str>,
) -> Option<ah_rest_api_contract::SessionLlmUsageEvent> {
    let entry = serde_json::from_str::<serde_json::Value>(event.raw_json.as_deref()?).ok()?;
    ah_llm_usage::claude_transcript_usage_event(&entry, event.sub_agent_id.is_some(), session_id)
}

#[cfg(test)]
mod request_capture_record_tests;

#[cfg(test)]
mod prevented_halts_leaves_tests;

#[cfg(test)]
mod state_feed_withdraw_tests;

#[cfg(unix)]
fn signal_recorded_child_process(agent_pid: Option<u32>, signal: u32) -> Result<()> {
    let Some(pid) = agent_pid else {
        anyhow::bail!("recorded child pid is unavailable");
    };
    let signal = libc::c_int::try_from(signal).context("recorded child signal exceeds c_int")?;
    let target = ah_recorder::signal_pty_process(pid, signal).with_context(|| {
        format!("failed to signal validated recorded child target for pid {pid} with {signal}")
    })?;
    if matches!(target, ah_recorder::PtySignalTarget::Process(_)) {
        warn!(
            agent_pid = pid,
            signal,
            "PTY child did not own an isolated session/process group; signalled only the child PID"
        );
    }
    Ok(())
}

fn deliver_recorded_child_signal(
    _session: &mut RecordingSession,
    agent_pid: Option<u32>,
    signal: u32,
) -> Result<()> {
    #[cfg(unix)]
    {
        signal_recorded_child_process(agent_pid, signal)
    }
    #[cfg(not(unix))]
    {
        let _ = (agent_pid, signal);
        _session.kill_child()
    }
}

/// The recorder's own escalation after a graceful stop of the recorded tree:
/// the command supervisor's grace, which it backs up (the supervisor already
/// escalates by itself; this covers a supervisor that does not).
#[cfg(unix)]
const RECORDED_CHILD_TERMINATION_GRACE_PERIOD: Duration =
    ah_proc_contain::command_supervisor::GRACE;
/// The same grace where there is no command supervisor (Windows).
#[cfg(not(unix))]
const RECORDED_CHILD_TERMINATION_GRACE_PERIOD: Duration = Duration::from_secs(5);
type RecordedChildTerminationDeadline = (tokio::time::Instant, u32);

/// Deliver a graceful lifecycle signal and arm one bounded escalation window.
/// Repeated signals do not move an existing deadline forward, so signal floods
/// cannot keep an uncooperative child alive indefinitely.
///
/// On Unix the PTY leader is the command supervisor, which accepts the request
/// from its parent (through its stop channel, then the signal) and sends the
/// signal to every member of the tree itself; it alone is signalled, as for
/// the forced stop, so the agent receives it once.
fn arm_recorded_child_termination(
    session: &mut RecordingSession,
    agent_pid: Option<u32>,
    signal: u32,
    deadline: &mut Option<RecordedChildTerminationDeadline>,
) {
    #[cfg(unix)]
    let delivered = agent_pid.context("recorded supervisor PID is unavailable").and_then(|pid| {
        let signal =
            libc::c_int::try_from(signal).context("recorded child signal exceeds c_int")?;
        session.signal_supervisor(pid, signal).map_err(Into::into)
    });
    #[cfg(not(unix))]
    let delivered = deliver_recorded_child_signal(session, agent_pid, signal);
    if let Err(error) = delivered {
        error!(signal, %error, "Failed to deliver graceful signal to recorded process tree");
        if let Err(kill_error) = session.kill_child() {
            error!(signal, error = %kill_error, "Fallback child termination failed");
        }
    }
    deadline.get_or_insert((
        tokio::time::Instant::now() + RECORDED_CHILD_TERMINATION_GRACE_PERIOD,
        signal,
    ));
}

fn force_recorded_child_termination(
    session: &mut RecordingSession,
    agent_pid: Option<u32>,
    supervised: bool,
) {
    // Keep the subreaper alive until it confirms retirement. Killing the
    // supervisor itself would orphan exactly the descendants it must reap.
    #[cfg(unix)]
    let signal = if supervised { libc::SIGUSR1 as u32 } else { 9 };
    #[cfg(not(unix))]
    let signal = {
        let _ = supervised;
        9
    };
    #[cfg(unix)]
    let delivered = if supervised {
        agent_pid.context("recorded supervisor PID is unavailable").and_then(|pid| {
            session.signal_supervisor(pid, signal as libc::c_int).map_err(Into::into)
        })
    } else {
        deliver_recorded_child_signal(session, agent_pid, signal)
    };
    #[cfg(not(unix))]
    let delivered = deliver_recorded_child_signal(session, agent_pid, signal);
    if let Err(error) = delivered {
        error!(%error, signal, "Failed to deliver forced stop to recorded process tree");
        if let Err(kill_error) = session.kill_child() {
            error!(error = %kill_error, "Fallback child kill failed");
        }
    }
}

/// Runtime mode for the recorder's rendering pipeline.
///
/// In `Headless` mode (default for `--headless`), PTY output is mirrored directly to stdout
/// via [`HeadlessPaneFilter`], providing a native terminal experience. The agent's TUI
/// renders natively in the tmux pane — native scrollback, text selection, and mouse all work.
///
/// In `Overlay` mode, an alternate screen is entered and a ratatui-based
/// [`SessionViewerViewModel`] renders the terminal content from the in-memory
/// `TerminalState`. This provides frame scrollback, snapshot navigation, and search — all
/// features that the native view cannot offer.
///
/// Toggling is done with F2 (configurable via `--overlay-key`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordMode {
    /// PTY output goes directly to stdout (filtered). Native experience.
    Headless,
    /// Alternate screen with ratatui session viewer overlay.
    Overlay,
}

/// The values the retired `--gutter` option accepted. The viewer no longer
/// draws a snapshot-indicator gutter (`specs/ah-agent-record.md` §3), so the
/// option is parsed only to keep existing launch lines working, and ignored.
#[derive(clap::ValueEnum, Clone, Debug)]
pub enum CliGutterPosition {
    Right,
    Left,
    None,
}

/// The size of the agent's PTY under the live viewer, for a viewer of
/// `outer_cols` x `outer_rows`: the viewer's whole width, and every row but
/// the status bar. Clamped to at least 1x1, because a just-opened pane can
/// report a size too small to hold anything.
fn compute_display_area_for_pty(outer_cols: u16, outer_rows: u16) -> (u16, u16) {
    let cols = outer_cols.max(1);
    let rows = outer_rows.saturating_sub(1).max(1);
    (cols, rows)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscAction {
    DismissTaskEntryOverlay,
    ExitSearch,
    /// Write ESC to the agent's PTY. The recorder keeps nothing of it.
    ForwardToAgent,
    /// The agent has exited: close the recorder and return to the dashboard.
    ExitRecorder,
}

#[derive(Debug, PartialEq, Eq)]
enum ShimSnapshotGateDecision {
    Accepted { pending_remaining: usize },
    RejectedNoPending,
    RejectedAlreadySnapshotted,
}

#[derive(Default)]
struct ShimSnapshotGate {
    snapshotted_executions: HashSet<String>,
}

impl ShimSnapshotGate {
    fn mark_snapshotted(&mut self, execution_id: &str) {
        self.snapshotted_executions.insert(execution_id.to_string());
    }

    fn has_snapshotted(&self, execution_id: &str) -> bool {
        self.snapshotted_executions.contains(execution_id)
    }

    fn try_accept_expected(
        &mut self,
        execution_id: &str,
        pending_expected_events: &AtomicUsize,
    ) -> ShimSnapshotGateDecision {
        if self.has_snapshotted(execution_id) {
            return ShimSnapshotGateDecision::RejectedAlreadySnapshotted;
        }

        let pending = pending_expected_events.load(Ordering::SeqCst);
        if pending == 0 {
            return ShimSnapshotGateDecision::RejectedNoPending;
        }

        let pending_remaining = pending_expected_events.fetch_sub(1, Ordering::SeqCst) - 1;
        self.mark_snapshotted(execution_id);
        ShimSnapshotGateDecision::Accepted { pending_remaining }
    }
}

/// The recording's OpenTelemetry span bridge (`specs/OpenTelemetry-Observability-Export.md`):
/// the session context is `AH_TRACEPARENT` (a recorder handed an exporter
/// without one starts its own trace), and the attributes are what the
/// launcher supplied with the exporter ([`RecordArgs::otel`]) over what the
/// recorder knows itself. `None` when there is neither a context to deliver
/// to the capture nor an exporter.
fn recorder_telemetry_for(args: &RecordArgs) -> Option<ah_recorder::RecorderTelemetry> {
    use ah_recorder::telemetry::{RecorderTelemetry, SessionAttributes};
    let own = SessionAttributes::from_recorder(
        args.session_id.as_deref(),
        args.agent_software.as_deref(),
        args.fs_snapshots.as_deref(),
    );
    let (emitter, attributes) = match args.otel.clone() {
        Some(setup) => (Some(setup.emitter), setup.attributes.or(own)),
        None => (None, own),
    };
    let trace = ah_recorder::trace_context::SessionTrace::from_process_env().or_else(|| {
        emitter.is_some().then(|| {
            ah_recorder::trace_context::SessionTrace::new(
                ah_recorder::trace_context::TraceContext::new_root(),
            )
        })
    })?;
    Some(RecorderTelemetry::new(emitter, trace, attributes))
}

/// Feed one of the agent's commands to the span bridge: its start and end
/// become an `ah.command_exec` span, and a process found not to be a command
/// after all (a launch wrapper) is dropped without one. These are the commands
/// the snapshot trigger below brackets, placed by the Anti-Halting Monitor's
/// rule (`ah_agents::AgentCommands`; `specs/AHR-Event-Fusion.md` § "How the
/// shim identifies top-level executions").
fn trace_agent_command(telemetry: &ah_recorder::RecorderTelemetry, event: &AgentCommandEvent) {
    match event {
        AgentCommandEvent::Started(event) | AgentCommandEvent::Ended(event) => {
            telemetry.observe_command_event(event);
        }
        AgentCommandEvent::Released { execution_id, .. } => {
            telemetry.forget_command(execution_id);
        }
    }
}

/// Pairs the starts of the agent's commands (`AgentCommandEvent::Started`)
/// with their ends.
///
/// The shim names the process every message is about in its execution id
/// (`ah_command_trace_proto::command_id_for_pid`), so an end pops exactly the
/// start of the process that ended. A producer that sends no process identity
/// sends the unattributed id `"0"` for every message; those starts and ends
/// still pair, first-in first-out within that shared id, which is the only
/// pairing such a producer allows.
#[derive(Default)]
struct AgentCommandTracker {
    by_execution_id: HashMap<String, VecDeque<AgentCommandKey>>,
    /// Command starts that have already been seen during this recording.
    ///
    /// The command trace shim can report multiple `CommandStart` events for
    /// the same process when shell wrappers exec through several executable
    /// paths. Some of those duplicate starts can arrive after the corresponding
    /// `CommandEnd`, so this set intentionally keeps retired `(execution_id,
    /// pid)` pairs instead of removing them on `pop_end`.
    seen_starts: HashSet<(String, u32)>,
}

struct AgentCommandKey {
    snapshot_key: String,
}

impl AgentCommandTracker {
    fn track_start(&mut self, execution_id: String, pid: u32) -> Option<String> {
        if !self.seen_starts.insert((execution_id.clone(), pid)) {
            return None;
        }

        let snapshot_key = format!("{execution_id}:pid:{pid}");
        self.by_execution_id
            .entry(execution_id.clone())
            .or_default()
            .push_back(AgentCommandKey {
                snapshot_key: snapshot_key.clone(),
            });
        Some(snapshot_key)
    }

    /// The process `pid` started as `execution_id` is not a command after all
    /// (`AgentCommandEvent::Released`): no end will pair with its start.
    fn release(&mut self, execution_id: &str, pid: u32) {
        let snapshot_key = format!("{execution_id}:pid:{pid}");
        if let Some(queue) = self.by_execution_id.get_mut(execution_id) {
            queue.retain(|key| key.snapshot_key != snapshot_key);
            if queue.is_empty() {
                self.by_execution_id.remove(execution_id);
            }
        }
    }

    fn pop_end(&mut self, execution_id: &str) -> Option<String> {
        let key = self.by_execution_id.get_mut(execution_id)?.pop_front()?;
        if self.by_execution_id.get(execution_id).is_some_and(VecDeque::is_empty) {
            self.by_execution_id.remove(execution_id);
        }
        Some(key.snapshot_key)
    }
}

/// Determine how an ESC keypress is handled in the live recorder viewer
/// (`specs/ah-agent-record.md` § "Keys in the live recorder"; the operator's
/// decision of 2026-10-30, HL22 of the Host-Home Launch Composition
/// milestones).
///
/// While the agent's TUI is in the foreground ESC is the agent's: every press,
/// the first and a second one alike, is written to its PTY, so the agent's own
/// ESC behaviour applies (interrupt a turn, close a dialog, Claude Code's and
/// Codex's own double-ESC gestures). The recorder keeps ESC only for its own
/// overlays while one is open, in this order:
/// 1. Dismiss the instruction overlay.
/// 2. End a search.
///
/// Once the agent has exited there is no agent to give it to, and ESC closes
/// the recorder. Closing a running session is
/// `keys:close-session-to-dashboard` ([`closes_session_to_dashboard`]).
fn resolve_esc_action(task_entry_visible: bool, search_active: bool, exited: bool) -> EscAction {
    if task_entry_visible {
        EscAction::DismissTaskEntryOverlay
    } else if search_active {
        EscAction::ExitSearch
    } else if exited {
        EscAction::ExitRecorder
    } else {
        EscAction::ForwardToAgent
    }
}

/// Build the switchable session the live viewer drives: it co-owns the native
/// view and the Agent Activity view through the same switchable session the
/// post-record viewer uses, so the footer offers the runtime switch and
/// `keys:toggle-agent-activity-ui` flips views. The Activity model is fed the
/// recorder's structured `SessionEvent` stream (`live_view_events_rx`); it has
/// no composer, since input to the agent is typed in its own TUI.
///
/// Boxed, and built outside [`execute`]: both view models are large, and
/// keeping them inline in `execute`'s future (and its debug-build poll frame)
/// overflows the entrypoint stack of the `ah <agent>` launch path.
#[inline(never)]
fn build_live_switchable_session(
    native: crate::view_model::session_viewer_model::SessionViewerViewModel,
    viewer_config: &ViewerConfig,
    settings: &crate::Settings,
    autocomplete: Arc<AutocompleteDependencies>,
    theme: &Theme,
    live_config: TerminalConfig,
    agent_display_name: Option<String>,
) -> Box<SwitchableSession> {
    let mut activity = crate::agent_session_loop::build_agent_activity_view_model(
        viewer_config,
        settings.clone(),
        Some(autocomplete),
        theme.clone(),
    );
    activity.set_show_task_entry(false);
    let mut session = Box::new(SwitchableSession::for_live_recording(
        native,
        activity,
        live_config,
        settings.clone(),
        theme.clone(),
        agent_display_name,
    ));
    // Name the leader the way this terminal lets the operator type it
    // (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ2).
    session.set_leader_form(crate::live_keys::LeaderForm::detect());
    // New conversation opens its session in Agent Harbor's own tmux, so it is
    // offered only when this session runs inside that server, not in the
    // operator's own multiplexer (`specs/Session-Viewer-Status-Bar.md`
    // SVSB-AREQ18, the operator's decision of 2026-12-02).
    session.set_multiplexer_is_agent_harbors(ah_mux::tmux::is_in_ah_tmux());
    // Next in inbox brings an item's own pane to the front before following
    // it here: a marked pane of the enclosing multiplexer, else the user's
    // focus command (`specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md`
    // § External focus commands).
    session.set_pane_navigator(Some(crate::external_focus::PaneNavigator::for_this_host()));
    session
}

/// Render the live viewer's active view: the agent's terminal (its row metadata
/// refreshed with auto-follow first, so it is current whenever it is shown) or
/// the Agent Activity view.
///
/// The frame is committed to the terminal in one piece with its cursor
/// (`specs/ah-agent-record.md` §6.0.6 CUR-AREQ5): it starts by hiding the
/// cursor, so the cursor is never seen at a cell being drawn, and ends with
/// what ratatui does not write (a hidden cursor's cell, the shape).
fn render_live_viewer(
    switchable: &mut SwitchableSession,
    viewer_config: &ViewerConfig,
    terminal: &mut LiveTerminal,
    hold: &crate::live_relay::FrameHold,
) -> std::io::Result<()> {
    use std::io::Write as _;
    update_row_metadata_with_autofollow(switchable.native_mut(), viewer_config);
    hold.hold();
    // Writes to the held output only append to the frame: they cannot fail.
    let _ = terminal.backend_mut().write_all(b"\x1b[?25l");
    let drawn = switchable.render(terminal);
    if drawn.is_ok() {
        let _ = terminal.backend_mut().write_all(&switchable.cursor_frame_suffix());
    }
    hold.release();
    let committed = terminal.backend_mut().flush();
    drawn.and(committed)
}

/// The shortest time between two frames of the live viewer (about 30 per
/// second). A full-screen render costs tens of milliseconds while an agent's
/// output arrives every few; see [`crate::frame_pacer`].
const LIVE_FRAME_INTERVAL: Duration = Duration::from_millis(33);

/// Draw one live-viewer frame through the relay. While the terminal is still
/// taking an earlier frame this one is skipped, unless `last`: the next is
/// drawn once it drains. The `last` frame (the live view is closing, and no
/// next one follows) is queued behind whatever the terminal has not taken
/// yet, which [`crate::live_relay::LiveRelay::finish`] then waits for.
fn draw_relayed_live_frame(
    switchable: &mut SwitchableSession,
    viewer_config: &ViewerConfig,
    terminal: &mut LiveTerminal,
    relay: &mut crate::live_relay::LiveRelay,
    last: bool,
) {
    if !last && !relay.begin_draw() {
        return;
    }
    if relay.take_full_redraw() {
        let _ = terminal.clear();
        // A refused frame may have carried a shape change.
        switchable.forget_cursor_shape();
    }
    let hold = relay.frame_hold();
    if let Err(e) = render_live_viewer(switchable, viewer_config, terminal, &hold) {
        error!("Failed to render viewer: {}", e);
        relay.frame_refused();
    }
}

/// What the agent asks of the mouse, for the live viewer's mouse mirror and
/// event forwarding (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ8): read from
/// its terminal state, and nothing once it has exited.
fn live_agent_mouse_tracking(
    recording_terminal_state: &Rc<RefCell<TerminalState>>,
    exited: bool,
) -> AgentMouseTracking {
    if exited {
        return AgentMouseTracking::default();
    }
    AgentMouseTracking::from_terminal_state(&recording_terminal_state.borrow())
}

/// Mirror the agent's mouse tracking onto the recorder's terminal
/// (LRK-AREQ8): write whatever mode change `mirror` computes for `tracking`,
/// recording what is enabled so every exit path disables it
/// (`terminal::cleanup_terminal`). `output` is the live relay's queued
/// terminal output, so a terminal that is not draining never blocks the loop
/// here and the change lands in order with the frames; the recorded modes
/// stay a superset of what may be on until teardown releases them all.
fn sync_live_mouse_mirror(
    output: &mut impl std::io::Write,
    mirror: &mut MouseMirror,
    tracking: AgentMouseTracking,
) {
    let bytes = mirror.sync(tracking);
    if bytes.is_empty() {
        return;
    }
    debug!(
        ?tracking,
        "Mirroring the agent's mouse tracking onto the recorder's terminal"
    );
    if let Err(error) = terminal::write_mouse_mirror_on(output, &bytes, &mirror.enabled_modes()) {
        warn!(%error, "Failed to mirror the agent's mouse tracking");
    }
}

/// Disables the mouse modes the live viewer mirrored when dropped, so an early
/// return or a panic unwinding out of the recorder loop leaves no mouse mode
/// on the terminal.
struct LiveMouseMirrorGuard;

impl Drop for LiveMouseMirrorGuard {
    fn drop(&mut self) {
        terminal::release_mirrored_mouse_modes();
    }
}

/// The recorded agent's concise display name (e.g. "Claude", "Codex") from
/// `--agent-software`, naming the destination TUI in the Agent Activity view's
/// footer switch affordance; `None` (⇒ "Switch to Native TUI") when unknown.
fn recorded_agent_short_name(args: &RecordArgs) -> Option<String> {
    recorded_agent_software(args).map(|software| software.short_display_name().to_string())
}

/// The recorded agent, from `--agent-software`; `None` when unknown.
fn recorded_agent_software(args: &RecordArgs) -> Option<AgentSoftware> {
    args.agent_software
        .as_deref()
        .and_then(|value| value.parse::<AgentSoftware>().ok())
}

/// What the status row needs to know about this recording: its agent, whose
/// row inset the native views match (SVSB-AREQ5), and whether it takes
/// snapshots, from the `--fs-snapshots` it was launched with (SVSB-AREQ1)
/// (`specs/Session-Viewer-Status-Bar.md`).
fn recorded_status_row_facts(
    args: &RecordArgs,
) -> crate::session_viewer_deps::SessionStatusRowFacts {
    let agent_software = recorded_agent_software(args);
    crate::session_viewer_deps::SessionStatusRowFacts {
        agent_software,
        fs_snapshot_mode: crate::view_model::session_indicators::FsSnapshotMode::from_selector(
            args.fs_snapshots.as_deref(),
        ),
        // What the agent's own screen shows at the version the launcher
        // probed (ACM-AREQ2), hidden from the native row (SVSB-AREQ16).
        agent_screen_facts: crate::view::status_bar::agent_screen_facts(
            agent_software,
            args.agent_version.as_deref(),
        ),
    }
}

/// Whether this recording is non-interactive, logged once with the reason.
///
/// The decision belongs here rather than inside the recorder: this is the
/// layer that knows the launch (`--non-interactive`, carried from the
/// launcher's own flag) and the ambient environment the `ah agent record`
/// process was started in. `ah_recorder::non_interactive` then applies the
/// prompt-suppressing defaults to the spawn without re-deciding anything
/// (`specs/Agent-Anti-Halting.md` § "Proactive Non-Interactive Defaults").
/// Whether a recorded launch hands its own standard input to the agent
/// (specs/CLI/direct-launchers.md § "One-shot launches fail fast"; the
/// operator approved it for non-interactive runs only, 2026-12-10).
///
/// Only a **one-shot** launch whose stdin is a pipe or a socket does: the
/// agent's own one-shot mode reading a stream from its caller, as a warm
/// one-shot session's `claude -p --input-format stream-json` does. An
/// interactive launch never does, even from a pipe: it keeps the terminal,
/// which a viewer, `ah attach` and the WebUI type into. A `--non-interactive`
/// launch keeps the stdin its adapter gives it, closed or a file holding the
/// prompt (Claude Code's), because its prompt comes with the launch; a pipe its
/// caller holds open would also stall an agent that reads stdin to its end
/// (HL11). A terminal, `/dev/null` or a file is never handed over.
// The handoff exists on Unix only; elsewhere only the tests call this.
#[cfg_attr(not(unix), allow(dead_code))]
fn stdin_is_handed_to_the_agent(
    one_shot: bool,
    non_interactive: bool,
    stdin_is_a_stream: bool,
) -> bool {
    one_shot && !non_interactive && stdin_is_a_stream
}

#[cfg(test)]
mod stdin_handoff_scope_tests {
    use super::stdin_is_handed_to_the_agent;

    /// Only a one-shot launch by the agent's own arguments, fed from a pipe
    /// or a socket, hands its stdin over: never an interactive launch (the
    /// operator, 2026-12-10), never `--non-interactive` (its closed stdin),
    /// never a stdin that is not a stream.
    #[test]
    fn only_a_one_shot_launch_fed_from_a_stream_hands_its_stdin_over() {
        assert!(stdin_is_handed_to_the_agent(true, false, true));
        assert!(
            !stdin_is_handed_to_the_agent(false, false, true),
            "an interactive launch from a pipe"
        );
        assert!(
            !stdin_is_handed_to_the_agent(true, true, true),
            "--non-interactive"
        );
        assert!(
            !stdin_is_handed_to_the_agent(true, false, false),
            "a terminal, /dev/null or a file"
        );
        assert!(!stdin_is_handed_to_the_agent(false, false, false));
    }
}

fn recorded_session_non_interactive(explicit: bool) -> bool {
    match ah_recorder::non_interactive::recorded_session_is_non_interactive(explicit) {
        Some(reason) => {
            info!(
                component = "ah-tui",
                operation = "non_interactive_defaults",
                reason = %reason,
                "this recording is unattended; the recorded command and everything it runs get \
                 the proactive non-interactive defaults for the variables the caller did not set"
            );
            true
        }
        None => false,
    }
}

/// Record an agent session with PTY capture
#[derive(Parser, Debug, Clone)]
pub struct RecordArgs {
    /// Whether the recorded command is a launcher whose broker reports gates
    /// (a direct launcher, such as `ah claude`, recording its own re-run): it
    /// may take the recording's gate link ([`records_launcher`]).
    #[arg(skip)]
    pub launcher_child: bool,
    /// Launcher-owned observation before recording teardown destroys process evidence.
    #[arg(skip)]
    pub before_teardown: Option<ah_recorder::passthrough_recorder::SessionExitObserver>,
    /// OpenTelemetry export of this recording's `ah.session` / `ah.turn` /
    /// `ah.command_exec` spans and session metrics: the exporter's emitter and
    /// the session attributes only the launcher knows
    /// (`specs/OpenTelemetry-Observability-Export.md`). `None` exports
    /// nothing; the recorder still delivers its current turn to the request
    /// capture. Setting it from layered configuration is milestone M4.
    #[arg(skip)]
    pub otel: Option<ah_recorder::telemetry::RecorderOtelSetup>,
    /// The session's live Anti-Halting Monitor (`[anti_halting]`, the
    /// session's notification channel), resolved by the launcher. `None`
    /// records without one; `--no-monitoring` disables it regardless. Boxed:
    /// the setup carries the whole monitor configuration, and these
    /// arguments are a variant of the CLI's command enum.
    #[arg(skip)]
    pub anti_halting: Option<Box<ah_agents::LiveAntiHaltingSetup>>,
    /// `[anti_halting.overload_resume]` (HD-AREQ6, `specs/Halt-Discovery.md`
    /// § "Resuming after an overload the proxy could not absorb" →
    /// Configuration), resolved and validated by the launcher the way
    /// `anti_halting` is. The recording's overload-resume rule runs under it;
    /// `max_attempts = 0` opens no episode. `None` runs the spec's defaults.
    #[arg(skip)]
    pub overload_resume: Option<ah_recorder::overload_resume::OverloadResumeConfig>,
    /// Command to execute
    #[arg(required_unless_present = "adopt", default_value = "")]
    pub command: String,

    /// `--adopt <hand-off file>`: take over a session from the runner before
    /// this one (`specs/Live-Upgrades.md` § Stop and resume).
    #[command(flatten)]
    pub adoption: crate::runner_adopt::AdoptArgs,

    /// Derives the resume arguments of this launch for an agent upgrade
    /// (`specs/Live-Upgrades.md` § Stop and resume, step 4). Set by the CLI,
    /// which owns the `ah <agent>` command definition it parses with; without
    /// it a runner cannot be replaced and refuses the preparation.
    #[arg(skip)]
    pub resume_launch: Option<crate::runner_handover::ResumeLaunchFn>,

    /// Says whether this launch runs in a sandbox, which an agent upgrade
    /// cannot adopt yet (`specs/Live-Upgrades.md` § Stop and resume, step 4).
    /// Set by the CLI with [`Self::resume_launch`]; without it a runner
    /// cannot tell and refuses the preparation.
    #[arg(skip)]
    pub launch_sandbox: Option<crate::runner_handover::LaunchSandboxFn>,

    /// Deliver events on the task manager's socket directly, as
    /// `AH_TASK_MANAGER_DIRECT_SOCKET=1` asks. Set by `--adopt` from the old
    /// runner's choice, because the successor's spawn withholds the variable.
    #[arg(skip)]
    pub direct_events: bool,

    /// Arguments to pass to the command
    #[arg(trailing_var_arg = true)]
    pub args: Vec<String>,

    /// Environment variable to set (can be specified multiple times)
    /// Format: KEY=VALUE
    #[arg(long = "env", value_name = "KEY=VALUE")]
    pub env_vars: Vec<String>,

    /// Output file path for .ahr recording (no file created if not specified)
    #[arg(short, long)]
    pub out_file: Option<PathBuf>,

    /// Brotli compression quality (0-11, default: 4)
    #[arg(long, default_value = "4")]
    pub brotli_q: u32,

    /// Target repository (filesystem path)
    #[arg(long)]
    pub repo: Option<String>,

    /// Terminal columns (default: current terminal width)
    #[arg(long, value_parser = parse_nonzero_terminal_dimension)]
    pub cols: Option<u16>,

    /// Session ID for logging (optional, for debugging)
    #[arg(long)]
    pub session_id: Option<String>,

    /// Agent software metadata for daemon-recorded foreground sessions.
    #[arg(long = "agent-software", value_name = "AGENT", hide = true)]
    pub agent_software: Option<String>,

    /// Agent model metadata for daemon-recorded foreground sessions.
    #[arg(long = "agent-model", value_name = "MODEL", hide = true)]
    pub agent_model: Option<String>,

    /// The agent's version, as the launcher detected it (`<agent> --version`),
    /// for the session's metadata. Without it the metadata records the
    /// `latest` stand-in, which no reader takes for a version.
    #[arg(long = "agent-version", value_name = "VERSION", hide = true)]
    pub agent_version: Option<String>,

    /// The native transcript of the session the recorded agent resumes, which
    /// the launcher installed before starting it (`ah session resume
    /// --agent`, `ah session resume-ahr`). The recorder follows this one file
    /// from its length at launch, so the resumed agent's new turns become
    /// conversation events and its history is not recorded again; every other
    /// transcript that existed before the launch stays ignored
    /// (`specs/AHR-Event-Fusion.md`, "Native Session Ownership Invariant").
    /// Needs `--agent-software` (Claude Code or Codex). Hidden: plumbing
    /// between a launcher and the recorder.
    #[arg(
        long = "follow-native-session",
        value_name = "PATH",
        hide = true,
        requires = "agent_software"
    )]
    pub follow_native_session: Option<PathBuf>,

    /// The `--follow-native-session` transcript is a native session resumed
    /// in place (`ah session resume --native`), not one installed from an
    /// archived recording. Its history before the resume is not in this
    /// recording, so the transcript is not listed in the ledger of recorded
    /// native sessions that `ah session import --upload` skips
    /// (`specs/Fleet-Session-Archive.md` §3 "Exclusions"). Hidden: plumbing
    /// between a launcher and the recorder.
    #[arg(
        long = "follow-native-session-in-place",
        hide = true,
        requires = "follow_native_session"
    )]
    pub follow_native_session_in_place: bool,

    /// The native session the recorded agent resumes in place by its id
    /// (Claude Code's `--resume <id>` among the agent's own arguments, which
    /// the launcher read), when the launcher names no transcript
    /// (`--follow-native-session`). The recorder finds that session's
    /// transcript in the native homes it records and follows it from its
    /// length, as an in-place resume, when it may
    /// (`ah_agents::prepare_recorder_session_watcher_resuming_id`); otherwise
    /// it records as before, the transcript ignored. Hidden: plumbing between
    /// a launcher and the recorder.
    #[arg(
        long = "resume-native-session",
        value_name = "ID",
        hide = true,
        requires = "agent_software",
        conflicts_with = "follow_native_session"
    )]
    pub resume_native_session: Option<String>,

    /// The new native session the recorded agent forks into, under this id
    /// its own arguments name (Claude Code's `--resume S --fork-session
    /// --session-id F`), which the launcher read. The fork's transcript,
    /// `F.jsonl`, opens with the copied history of the session it forks; the
    /// recorder follows it from the fork's own records when it is new, born
    /// during the launch and declares the launch's workspace
    /// (`specs/AHR-Event-Fusion.md`, "Native Session Ownership Invariant",
    /// rule 4, the fork exception). Without it, the recorder reads the fork
    /// from the recorded command's own arguments after its first `--` (the
    /// `ah claude … --` passthrough). Hidden: plumbing between a launcher and
    /// the recorder.
    #[arg(
        long = "fork-native-session",
        value_name = "ID",
        hide = true,
        requires = "agent_software",
        conflicts_with_all = ["follow_native_session", "resume_native_session"]
    )]
    pub fork_native_session: Option<String>,

    /// The session the `--fork-native-session` fork copies (Claude Code's
    /// `--resume S`), whose records open the fork's transcript and may
    /// declare it. Hidden: plumbing between a launcher and the recorder.
    #[arg(
        long = "fork-native-origin",
        value_name = "ID",
        hide = true,
        requires = "fork_native_session"
    )]
    pub fork_native_origin: Option<String>,

    /// How a stalled command is delivered to the agent: `auto` (the agent's
    /// capability record decides), `monitor` (on the session's notification
    /// queue, with backoff reminders) or `auto_background`. Overrides
    /// `[anti_halting.process_timeouts] mode` and
    /// `AH_ANTI_HALTING_PROCESS_TIMEOUTS_MODE`.
    #[arg(
        long = "process-timeouts-mode",
        value_name = "MODE",
        value_parser = ["auto", "monitor", "auto_background"]
    )]
    pub process_timeouts_mode: Option<String>,

    /// Terminal rows (default: current terminal height)
    #[arg(long, value_parser = parse_nonzero_terminal_dimension)]
    pub rows: Option<u16>,

    /// Disable live viewer (headless mode).
    ///
    /// In headless mode, the agent's native TUI renders directly in the tmux pane.
    /// Press the overlay key (default: F2) to toggle a scrollback/search overlay.
    #[arg(long)]
    pub headless: bool,

    /// This recording is unattended: the agent takes one turn and exits, and
    /// no person is at the other end of its terminal.
    ///
    /// Set by the launcher from its own `--non-interactive`
    /// (`ah agent start --non-interactive`, which is how the REST executor
    /// runs every task). It turns on the proactive non-interactive defaults
    /// of `specs/Agent-Anti-Halting.md` § "Proactive Non-Interactive
    /// Defaults": the prompt-suppressing environment every command the
    /// recording runs inherits, and the recorded command's own
    /// prompt-suppressing flags — never over a value or flag the caller
    /// wrote. Hidden, because it is plumbing between the launcher and the
    /// recorder rather than something a person types; `--headless` is a
    /// different question (whether the live viewer draws) and does not imply
    /// it.
    #[arg(long = "non-interactive", hide = true)]
    pub non_interactive: bool,

    /// Function key number (1-12) that toggles the overlay in headless mode.
    ///
    /// The overlay provides frame scrollback, snapshot navigation, and search
    /// while headless mode provides native terminal rendering. Default: 2 (F2).
    /// The overlay is drawn on stdout, so when stdout is not a terminal (a
    /// pipe or a file) the key does nothing special and reaches the agent.
    #[arg(long, default_value = "2", value_name = "N")]
    pub overlay_key: u8,

    /// Deprecated and ignored. The viewer draws no snapshot-indicator gutter;
    /// the agent's terminal gets the viewer's whole width
    /// (`specs/ah-agent-record.md` §3).
    #[arg(long, value_enum, hide = true)]
    pub gutter: Option<CliGutterPosition>,

    /// Deprecated and ignored, with `--gutter`, whose column it drew into.
    #[arg(long, default_value_t = false, hide = true)]
    pub line_numbers: bool,

    /// Render the Agent Activity TUI instead of the raw terminal viewer
    #[arg(long, default_value_t = false)]
    pub agent_activity_ui: bool,

    /// Whether the agent has hook-based snapshot support (PostToolUse hooks,
    /// plugins). When true, shim-triggered snapshots are suppressed because
    /// hooks provide more precise snapshot timing (one per tool use).
    #[arg(long, default_value_t = false)]
    pub hooks_available: bool,

    /// Disable request/command monitoring features for this recording.
    ///
    /// When set, terminal recording still works but request capture,
    /// command-trace shim injection, expected-event notifications, and snapshot
    /// indicators that depend on those sources are disabled.
    #[arg(long = "no-monitoring", default_value_t = false)]
    pub no_monitoring: bool,

    /// Path to the task manager socket for event streaming and coordination
    #[arg(long, value_name = "PATH")]
    pub task_manager_socket: Option<String>,

    /// How long an attempt to start the local daemon took that already failed
    /// in this process — set by an in-process caller, never a flag.
    ///
    /// A recorded foreground launch starts the daemon before it registers its
    /// session row; when that fails, this recorder's daemon client starts
    /// inside the failure's backoff window instead of repeating the same
    /// discovery before the first event
    /// (`ah_server::recorder::DaemonSessionClient::defer_discovery_after_failure`).
    #[arg(skip)]
    pub daemon_unreachable_after: Option<std::time::Duration>,

    /// Where the recorder leaves the terminal status it emitted for its
    /// agent ([`RecorderTerminalStatus`]); set in process, never a flag.
    #[arg(skip)]
    pub terminal_status: Option<RecorderTerminalStatus>,

    /// The launch's stop-signal handling, to take over once this recorder's
    /// own is installed ([`StopSignalHandover`]); set in process, never a
    /// flag. A recorded foreground launch handles stop signals from before it
    /// registers its row, so a signal before the recorder handles them
    /// settles the row instead of leaving it `running` (G5).
    #[arg(skip)]
    pub stop_signal_handover: StopSignalHandover,

    /// The version line of the `ah` binary that runs this recorder, as
    /// `ah --version` prints it after `ah ` (`ah_cli::version`'s
    /// `long_version_string`): the live viewer's leader-mode row and its
    /// version popup show it (`specs/Session-Viewer-Status-Bar.md`
    /// SVSB-AREQ12). Set in process by that binary, never a flag; `None`
    /// reads `unknown`.
    #[arg(skip)]
    pub ah_version: Option<String>,

    /// Enable passthrough mode (shim-launched); exposes session socket for followers
    #[arg(long, default_value_t = false)]
    pub passthrough: bool,

    /// Original command string (as rendered by the shim) for telemetry
    #[arg(long, value_name = "CMD")]
    pub cmd: Option<String>,

    /// Path to the session socket used by follower terminals
    #[arg(long, value_name = "PATH")]
    pub session_socket: Option<String>,

    /// The session socket serves this recording's viewers only and is not
    /// exported to the recorded command as `AH_CMDTRACE_SESSION_SOCKET`.
    ///
    /// An interactive launch's runner (`ah claude`, …) binds one so its
    /// viewers attach to it, but the export would turn on the command-trace
    /// shim's exec rewrite inside the agent, which those launches never had
    /// (issue `2026-10-17-an-agents-first-exec-under-a-session-socket-recording-clobbers-the-recorder`).
    #[arg(skip)]
    pub private_session_socket: bool,

    /// Optional parent recorder socket (when nested)
    #[arg(long, value_name = "PATH")]
    pub parent_recorder_socket: Option<String>,

    /// Write a runner manifest once the recorder process has claimed
    /// ownership of the session. Used by daemon hot-upgrade tests and
    /// package hooks to prove the long-lived runner PID and payload root.
    #[arg(long = "runner-manifest", value_name = "PATH", hide = true)]
    pub runner_manifest: Option<PathBuf>,

    /// Supervision flags the daemon passes.
    #[command(flatten)]
    pub supervision: runner_supervision::RunnerSupervisionArgs,

    /// Path to the LLM proxy notification socket for receiving expected events.
    /// When set, the recorder connects to this socket to receive tool_use
    /// notifications from the LLM proxy, enabling deterministic shim snapshots
    /// (only trigger snapshots for expected tool calls, not arbitrary child
    /// process exits).
    #[arg(long = "notification-socket", value_name = "PATH")]
    pub notification_socket: Option<String>,

    /// Optional bytes to inject directly into the recorded child PTY after
    /// startup. This is a general test harness escape hatch for interactive
    /// TUIs that prefill an initial prompt but wait for explicit submission.
    /// They are typed once the child's prompt takes keys as typed (it reads
    /// its terminal key by key and has turned bracketed paste on), or after
    /// 10 s for a child that never does. The headless passthrough recorder
    /// (`--passthrough --headless`) does not type them.
    #[arg(
        long = "initial-input",
        value_name = "TEXT",
        hide = true,
        env = "AH_RECORD_INITIAL_INPUT"
    )]
    pub initial_input: Option<String>,

    /// Delay before injecting --initial-input, counted from when the child's
    /// prompt takes keys as typed (see --initial-input).
    #[arg(
        long = "initial-input-delay-ms",
        value_name = "MS",
        default_value_t = 750,
        hide = true,
        env = "AH_RECORD_INITIAL_INPUT_DELAY_MS"
    )]
    pub initial_input_delay_ms: u64,

    /// Delay between injected initial-input text and its trailing submit key.
    ///
    /// Some native TUIs render pasted text before they are ready to accept the
    /// submit key. Keeping this separately configurable lets tests tune the
    /// submit gap without delaying the whole process spawn path.
    #[arg(
        long = "initial-input-submit-delay-ms",
        value_name = "MS",
        default_value_t = 500,
        hide = true,
        env = "AH_RECORD_INITIAL_INPUT_SUBMIT_DELAY_MS"
    )]
    pub initial_input_submit_delay_ms: u64,

    /// Optional task prompt metadata for daemon-recorded foreground sessions.
    ///
    /// This is intentionally hidden: launchers pass it so REST/WebUI session
    /// inspection can show a meaningful task title for foreground recordings.
    #[arg(
        long = "task-prompt",
        value_name = "TEXT",
        hide = true,
        env = "AH_RECORD_TASK_PROMPT"
    )]
    pub task_prompt: Option<String>,

    /// Optional workspace provider metadata for daemon-recorded foreground
    /// sessions.
    ///
    /// Hidden launchers use this to distinguish review/task sessions running
    /// in prepared worktrees, devcontainers, or VMs from plain in-place
    /// local sessions in REST/WebUI inspection.
    #[arg(
        long = "workspace-provider",
        value_name = "PROVIDER",
        hide = true,
        env = "AH_RECORD_WORKSPACE_PROVIDER"
    )]
    pub workspace_provider: Option<String>,

    /// The `--fs-snapshots` selector the launch runs with, recorded as session
    /// metadata so a session view can say why it has no snapshot
    /// (`disable` takes none).
    #[arg(
        long = "fs-snapshots",
        value_name = "SELECTOR",
        hide = true,
        env = "AH_RECORD_FS_SNAPSHOTS"
    )]
    pub fs_snapshots: Option<String>,

    /// Enable the unattended native-TUI question pipe (Agent-Question-Automation
    /// M12): when the recorded agent renders a question on its terminal, the
    /// recorder parks it (surfacing `SessionAwaitingInput` + `AgentQuestion`)
    /// and, in this mode, the Manager answers it by injecting the selection
    /// keystrokes into the PTY (the recommended option). Without this flag the
    /// pipe still parks + surfaces the question for a human to answer directly
    /// in the session UI.
    ///
    /// Hidden: launchers/the daemon set it when running a native-TUI agent
    /// unattended (background/`--auto-answer`).
    #[arg(
        long = "native-tui-auto-answer",
        hide = true,
        default_value_t = false,
        env = "AH_RECORD_NATIVE_TUI_AUTO_ANSWER"
    )]
    pub native_tui_auto_answer: bool,

    /// Optional structured remote starting-point metadata for daemon-recorded
    /// foreground sessions.
    ///
    /// Hidden launchers pass a JSON object via environment so AHR session
    /// metadata can distinguish default in-place remote workdirs from overlay
    /// remote sessions without carrying host/auth material.
    #[arg(
        long = "remote-starting-point",
        value_name = "JSON",
        hide = true,
        env = "AH_RECORD_REMOTE_STARTING_POINT"
    )]
    pub remote_starting_point: Option<String>,

    /// Where this session's safety measurements and decisions live: the
    /// enforcement self-test's verdict, the filesystem-sandbox probe's
    /// verdict, and the log of every safety-prompt decision
    /// (`specs/Agent-Safety-Prompts.md`).
    ///
    /// The recorder exports it to the recorded child as
    /// `AH_SESSION_STATE_DIR`, because the party that *builds* the sandbox is
    /// the agent launcher one level down and it is the only one that can
    /// measure the sandbox from inside it. Unset means the recorder picks a
    /// directory under the session's recording.
    #[arg(
        long = "session-state-dir",
        value_name = "DIR",
        hide = true,
        env = "AH_SESSION_STATE_DIR"
    )]
    pub session_state_dir: Option<String>,

    /// The resolved `--auto-answer` category set for this session.
    ///
    /// The recorder needs the set, not only the native-TUI auto-answer
    /// boolean, because `safety-prompts` is a category of its own that `all`
    /// deliberately does not include: answering a third-party agent's
    /// destructive-command confirmation is gated separately
    /// (`specs/Agent-Safety-Prompts.md` § "Auto-accepting safety prompts").
    #[arg(
        long = "auto-answer",
        value_enum,
        value_delimiter = ',',
        value_name = "SET",
        hide = true,
        env = "AH_AUTO_ANSWER"
    )]
    pub auto_answer: Option<Vec<ah_domain_types::AutoAnswerCategory>>,

    /// The HOME the agent will really be presented, as the LAUNCHER resolved
    /// it (milestone S4 of `specs/Agent-Safety-Prompts.md`).
    ///
    /// The recorder cannot see it otherwise, and that matters for exactly one
    /// reason: a launcher that provisions an isolated home *inside* its own
    /// launch (`AgentLaunchConfig::uses_isolated_home`) presents a home the
    /// recorded child's `--env HOME=...` does not name, so the session's
    /// removal policy would protect the recorder's home instead of the
    /// agent's. The agent's home would then be covered only by the
    /// writable-root rule — a removal outside every writable root is denied —
    /// rather than as a critical path with its own criticality, which is what
    /// the spec's `Criticality::Home` is for.
    ///
    /// It is the launcher's *resolved* path, not a flag: the launcher derives
    /// it the same way `ah agent start` does
    /// (`AgentStartArgs::managed_agent_home_path`), one level before it spawns
    /// the recorder. Unset means the recorder falls back to what the child's
    /// environment names, which is the right answer whenever the launcher is
    /// told the home with `--env HOME=...`.
    #[arg(
        long = "agent-home",
        value_name = "DIR",
        hide = true,
        env = "AH_AGENT_HOME"
    )]
    pub agent_home: Option<String>,

    /// The Class 1 publisher a safety prompt the gate refused is announced
    /// through, resolved by the launcher the way `anti_halting` is.
    ///
    /// `None` leaves such a halt visible only in the recorder's log and in
    /// the session UI's Input-Required card — which is why the recorder warns
    /// loudly when it parks one without a channel.
    #[arg(skip)]
    pub safety_prompt_notifier: Option<crate::session_safety::SafetyPromptNotifierHandle>,

    /// This session was launched unattended: nobody is expected to be
    /// watching it (HD-AREQ2, `specs/Halt-Discovery.md` § "Session silence
    /// detection", "one started with a task or `/goal` … or one marked
    /// non-interactive").
    ///
    /// Set by `ah_core::agent_executor` for every recorded launch whose
    /// output config is non-interactive — a REST or dashboard session, a
    /// fleet driver's, `ah task --non-interactive`. **Read only by the
    /// `turn_ended` silence rule.** It is deliberately not
    /// [`Self::non_interactive`]: that flag also decides the PTY child's
    /// environment, and widening it would change how agents run rather than
    /// only which silences are reported.
    #[arg(
        long = "unattended-launch",
        hide = true,
        env = "AH_RECORD_UNATTENDED_LAUNCH"
    )]
    pub unattended_launch: bool,

    /// The Class 1 publisher a session-silence incident is delivered through
    /// (HD-AREQ2), resolved by the launcher the way `anti_halting` is.
    ///
    /// `None` still records the incident in the AHR file — the investigator
    /// reads it there — it just reaches no reader's queue.
    #[arg(skip)]
    pub proxy_silence_notifier: Option<ProxySilenceNotifierHandle>,

    /// `[anti_halting.proxy_silence.investigator]` as JSON, for the launch a
    /// silence incident starts under `on_silence = "investigate"`
    /// (HD-AREQ3, `specs/Halt-Discovery.md` § "Investigation of silent
    /// sessions").
    ///
    /// Resolved by the **launcher**, which is the layer that loads the
    /// configuration and applies the monotonic policy floor to
    /// `on_silence`; by the time the setting reaches this process the
    /// decision to investigate has already been made and floored, and these
    /// keys only shape the launch it asked for. Absent means the spec's
    /// defaults, which investigate and file nothing, because
    /// `issue_repository` is then empty.
    ///
    /// A value that does not parse is reported and the defaults are used:
    /// a silence that is worth investigating is not worth refusing to
    /// record over a configuration key.
    #[arg(
        long = "silence-investigator",
        value_name = "JSON",
        hide = true,
        env = "AH_RECORD_SILENCE_INVESTIGATOR"
    )]
    pub silence_investigator: Option<String>,

    /// The agent of a one-shot launch, whose output the recorder watches
    /// (`specs/CLI/direct-launchers.md` § "One-shot launches fail fast",
    /// [`ah_agents::one_shot::OneShotOutputWatch`]). When the agent prints
    /// its login prompt the recorder stops it and fails with a message saying
    /// how to log in; when it prints nothing for a long time the recorder
    /// stops it the same way if its one-shot mode streams its output
    /// (OpenCode), and otherwise says so once. `None` (every interactive
    /// launch) watches nothing.
    #[arg(skip)]
    pub one_shot_agent: Option<ah_domain_types::AgentSoftware>,

    /// The remote LLM proxy the recorded launch routes through, as the JSON
    /// object [`RecordedLlmProxy`] (`{"url", "capture_session_id"}`), recorded
    /// as `session_metadata.llm_proxy` so the remote proxy's capture log can
    /// be correlated with this recording (`specs/Remote-LLM-Proxy-Launch.md` § Client
    /// side, step 4; decision Q15 of the Remote LLM Proxy milestones).
    ///
    /// Read from [`RECORD_LLM_PROXY_ENV`] only: it is deliberately not a
    /// command-line option. It never carries the device token.
    #[arg(skip = std::env::var(RECORD_LLM_PROXY_ENV).ok())]
    pub llm_proxy: Option<String>,
    /// The hub's feed of the remote proxy's usage records of this session
    /// (`specs/LLM-Request-Capture.md` LRC-AREQ1, "remote proxy"), set by a
    /// launcher in remote-proxy mode that knows the hub; the recorder reads it
    /// for the live view, the recording and the daemon
    /// ([`crate::live_usage_feed`]).
    #[arg(skip)]
    pub remote_usage: Option<crate::live_usage_feed::RemoteUsageFeed>,

    /// The launcher resolved the launch's LLM route before starting the
    /// recorder: [`Self::llm_proxy`] is set exactly when it is a remote-relay
    /// launch. A direct launcher (`ah claude`, …) resolves it
    /// (`remote_llm_proxy::prepare_recorded_launch`); a recorded `ah agent
    /// start` started any other way may resolve remote mode by itself, out of
    /// the recorder's sight. Only with the route resolved does the recorder
    /// declare that nothing captured a monitored launch
    /// ([`recorder_sources_declaration`]), since a relay it cannot see would
    /// hold the traffic.
    ///
    /// Set by an in-process launcher, or from [`RECORD_LLM_ROUTE_RESOLVED_ENV`]
    /// (`1`) for a recorder started as a command.
    #[arg(skip = std::env::var(RECORD_LLM_ROUTE_RESOLVED_ENV).is_ok_and(|value| value == "1"))]
    pub llm_route_resolved: bool,
}

/// The environment variable a launcher that resolved the LLM route sets to
/// `1` ([`RecordArgs::llm_route_resolved`]).
pub const RECORD_LLM_ROUTE_RESOLVED_ENV: &str = "AH_RECORD_LLM_ROUTE_RESOLVED";

/// The environment variable a launcher hands the recorder the remote LLM
/// proxy's session metadata in ([`RecordArgs::llm_proxy`]).
pub const RECORD_LLM_PROXY_ENV: &str = "AH_RECORD_LLM_PROXY";

/// `session_metadata.llm_proxy`: which remote LLM proxy a recorded launch
/// went through and the capture session its requests are logged under. Both
/// are non-secret; the proxy binds the capture session to the device token,
/// which is never recorded.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedLlmProxy {
    /// The proxy's `https://` origin.
    pub url: String,
    /// The capture session id the proxy issued.
    pub capture_session_id: String,
    /// For an account whose login the proxy holds, the capture session's
    /// non-secret `placeholder` descriptor (`specs/Remote-LLM-Proxy-Placeholder-Logins.md`
    /// § What the device's agent sees), handed to the inner launch, which
    /// writes the agent's placeholder login from it. Not recorded in the
    /// session metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<serde_json::Value>,
    /// The capture-session request body the session was opened with, handed
    /// to the inner launch so its relay opens a replacement with exactly the
    /// same request when the proxy closes this session (LRC-AREQ5 of
    /// `specs/LLM-Request-Capture.md`). Not recorded in the session metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_request: Option<serde_json::Value>,
}

impl RecordedLlmProxy {
    /// Parse and validate the [`RECORD_LLM_PROXY_ENV`] value: the two fields
    /// (and an optional `placeholder` object of at most 1 KiB), an `https://`
    /// URL without whitespace, and a capture session id of 1-128 letters,
    /// digits, `-`, `_` and `.`. `None` (with a warning that
    /// does not echo the value) for anything else, so a malformed value is
    /// never recorded.
    pub fn parse(value: &str) -> Option<Self> {
        let parsed: Self = match serde_json::from_str(value) {
            Ok(parsed) => parsed,
            Err(_) => {
                warn!("Ignoring {RECORD_LLM_PROXY_ENV}: not a {{url, capture_session_id}} object");
                return None;
            }
        };
        let url_ok = parsed.url.starts_with("https://")
            && parsed.url.len() <= 2048
            && !parsed.url.chars().any(|c| c.is_whitespace() || c.is_control());
        let id_ok = !parsed.capture_session_id.is_empty()
            && parsed.capture_session_id.len() <= 128
            && parsed
                .capture_session_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
        let placeholder_ok = parsed.placeholder.as_ref().is_none_or(|placeholder| {
            placeholder.is_object() && placeholder.to_string().len() <= 1024
        });
        // The proxy accepts at most 64 KiB of capture-session request.
        let request_ok = parsed
            .capture_request
            .as_ref()
            .is_none_or(|request| request.is_object() && request.to_string().len() <= 64 * 1024);
        if url_ok && id_ok && placeholder_ok && request_ok {
            Some(parsed)
        } else {
            warn!(
                "Ignoring {RECORD_LLM_PROXY_ENV}: invalid url, capture session id or placeholder"
            );
            None
        }
    }

    /// The [`RECORD_LLM_PROXY_ENV`] value for this record.
    pub fn to_env_value(&self) -> String {
        let mut value =
            serde_json::json!({ "url": self.url, "capture_session_id": self.capture_session_id });
        if let Some(placeholder) = &self.placeholder {
            value["placeholder"] = placeholder.clone();
        }
        if let Some(request) = &self.capture_request {
            value["capture_request"] = request.clone();
        }
        value.to_string()
    }
}

/// Extract branch points from a recorded session
#[derive(Parser, Debug, Clone)]
pub struct BranchPointsArgs {
    /// Path to the .ahr recording file or session ID
    #[arg(value_name = "SESSION")]
    pub session: String,

    /// Output format: json, md, or csv
    #[arg(short, long, default_value = "json")]
    pub format: String,

    /// Include terminal lines in output (default: true)
    #[arg(long)]
    pub include_lines: Option<bool>,

    /// Include snapshot metadata in output (default: true)
    #[arg(long)]
    pub include_snapshots: Option<bool>,
}

/// Send an SSE event through the unnamed pipe
/// Open a `DaemonSessionClient` for routing `SessionEvent`s to the unified
/// daemon's `events.ahr` (M13b). Mirrors the M13a pattern: discovery via the
/// standard PID file + control_sock; the legacy `task_manager_socket` arg is
/// retained at the call site for non-event PTY framing.
fn daemon_spawn_args_for_recording() -> (
    Vec<std::ffi::OsString>,
    Vec<(std::ffi::OsString, std::ffi::OsString)>,
) {
    daemon_spawn_args_for(
        daemon_pid_file_path_for_recording(),
        daemon_control_socket_path_for_recording(),
    )
}

/// [`daemon_spawn_args_for_recording`] for the daemon at `pid_file` and
/// `control_sock`.
fn daemon_spawn_args_for(
    pid_file: PathBuf,
    control_sock: PathBuf,
) -> (
    Vec<std::ffi::OsString>,
    Vec<(std::ffi::OsString, std::ffi::OsString)>,
) {
    let exe = std::env::var_os("AH_BIN")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from("ah"));
    let log_file = ah_logging::daemon_log_path();
    if let Some(parent) = log_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let task_manager_sock = ah_core::task_manager_wire::task_manager_socket_path();

    (
        vec![
            exe.into(),
            "--log-file".into(),
            log_file.into(),
            "daemon".into(),
            "serve".into(),
            "--daemon-child".into(),
            "--pid-file".into(),
            pid_file.into(),
            "--control-sock".into(),
            control_sock.into(),
            "--task-manager-sock".into(),
            task_manager_sock.into(),
            "--rest-port".into(),
            "0".into(),
        ],
        std::env::vars_os().collect(),
    )
}

fn daemon_pid_file_path_for_recording() -> PathBuf {
    std::env::var_os("AH_DAEMON_PID_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(ah_server::paths::default_pid_file_path)
}

fn daemon_control_socket_path_for_recording() -> PathBuf {
    std::env::var_os("AH_DAEMON_CONTROL_SOCK")
        .map(PathBuf::from)
        .unwrap_or_else(ah_server::paths::default_control_socket_path)
}

/// The daemon discovery a recorder that reports to the local daemon runs
/// ([`ah_server::recorder::DaemonSessionClient`]): its PID file, control
/// socket and the `daemon serve` command it starts one with, accepting any
/// daemon payload that is running (a recorder never replaces a daemon).
///
/// For a command the recorder records that must reach the same daemon
/// before the recorder's first event does — `ah agent start` registering the
/// session row it runs in — without racing the recorder's own start: both
/// discoveries take the same per-PID-file spawn lock, so one starts the daemon
/// and the other joins it.
#[must_use]
pub fn recording_daemon_ensure_options() -> ah_server::client::EnsureDaemonOptions {
    recording_daemon_ensure_options_at(
        daemon_pid_file_path_for_recording(),
        daemon_control_socket_path_for_recording(),
    )
}

/// [`recording_daemon_ensure_options`] for a daemon whose coordinates the
/// caller was handed rather than reads from its own `AH_DAEMON_*`: the Harbor
/// ACP wrapper of a recorded launch, which runs after `ah agent start` scrubbed
/// them (`ah_core::task_manager_wire::AcpClientDaemon`).
///
/// A daemon that is not running there is started over the spawn route the
/// session's recorder advertised for the same PID file
/// (`ah_server::daemon_spawn_route`), so the recorder starts it with its own
/// environment; `spawn_env` (this process's) is used only where there is no
/// such route.
#[must_use]
pub fn recording_daemon_ensure_options_at(
    pid_file: PathBuf,
    control_sock: PathBuf,
) -> ah_server::client::EnsureDaemonOptions {
    let (spawn_args, spawn_env) = daemon_spawn_args_for(pid_file.clone(), control_sock.clone());
    ah_server::client::EnsureDaemonOptions {
        pid_file_path: pid_file,
        control_sock_path: control_sock,
        spawn_args,
        spawn_env,
        expected_version: None,
        version_match: ah_server::client::PayloadVersionMatch::Exact,
        overall_timeout: ah_server::client::daemon_discovery_timeout(),
        launchd_registration: None,
    }
}

fn open_daemon_session_client(
    session_id: &str,
    daemon_unreachable_after: Option<std::time::Duration>,
) -> ah_server::recorder::DaemonSessionClient {
    let pid_file_path = daemon_pid_file_path_for_recording();
    let control_sock_path = daemon_control_socket_path_for_recording();
    let (spawn_args, spawn_env) = daemon_spawn_args_for_recording();
    let mut client = ah_server::recorder::DaemonSessionClient::open(
        session_id.to_string(),
        pid_file_path,
        control_sock_path,
        spawn_args,
        spawn_env,
    );
    if let Some(cost) = daemon_unreachable_after {
        client.defer_discovery_after_failure(cost);
    }
    client
}

/// Number `event` on `client` and publish the highest number assigned in
/// `emitted`, before anything is sent. The runner's final manifest reads
/// `emitted` as its `last_emitted_frame_seq` (`specs/Live-Upgrades.md` § Stop
/// and resume, step 5); published only after the flush, as it was, it
/// undercounts while a send is stalled (a daemon slow to read), and the
/// successor's first event then takes the number of the one in flight, which
/// the daemon drops as a duplicate.
fn number_before_sending(
    client: &mut ah_server::recorder::DaemonSessionClient,
    event: SessionEvent,
    emitted: &std::sync::atomic::AtomicU64,
) {
    client.enqueue(event);
    emitted.store(
        client.last_assigned_seq(),
        std::sync::atomic::Ordering::SeqCst,
    );
}

async fn send_daemon_session_event_best_effort(
    client: &mut ah_server::recorder::DaemonSessionClient,
    event: SessionEvent,
    emitted: &std::sync::atomic::AtomicU64,
    description: &str,
) {
    number_before_sending(client, event, emitted);
    match tokio::time::timeout(std::time::Duration::from_secs(2), client.flush_pending()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => warn!(%error, %description, "Failed to send passthrough session event"),
        Err(_) => warn!(%description, "Timed out sending passthrough session event"),
    }
}

/// Owns the structured-event path for a passthrough recorder.
///
/// A REST-owned recorder requests the direct socket with
/// `AH_TASK_MANAGER_DIRECT_SOCKET=1`; standalone recorders keep the daemon's
/// reconnect-with-resume path. Native session events use this same forwarder
/// after the recorder watcher has proved source ownership, so the REST server
/// never needs a second filesystem discovery pass.
struct PassthroughSessionEventForwarder {
    sender: mpsc::Sender<SessionEvent>,
    task: tokio::task::JoinHandle<()>,
    /// How many frames this runner's uplink has assigned a sequence: the
    /// daemon client's `SessionEventSeq` counter, or, delivering directly (no
    /// counter on the wire), the events written. It is the
    /// `last_emitted_frame_seq` of the runner's final manifest.
    emitted: Arc<std::sync::atomic::AtomicU64>,
}

const PASSTHROUGH_EVENT_FORWARDER_CAPACITY: usize = 512;

impl PassthroughSessionEventForwarder {
    async fn start(
        task_manager_socket: &str,
        session_id: &str,
        daemon_unreachable_after: Option<std::time::Duration>,
        prefer_direct: bool,
        continue_from: Option<u64>,
    ) -> Result<Self> {
        Self::start_with_mode(
            task_manager_socket,
            session_id,
            prefer_direct,
            daemon_unreachable_after,
            continue_from,
        )
        .await
    }

    async fn start_with_mode(
        task_manager_socket: &str,
        session_id: &str,
        prefer_direct: bool,
        daemon_unreachable_after: Option<std::time::Duration>,
        continue_from: Option<u64>,
    ) -> Result<Self> {
        // A runner that adopted a session continues the numbering of the one
        // it replaced (`specs/Live-Upgrades.md` § Stop and resume, step 5).
        let emitted = Arc::new(std::sync::atomic::AtomicU64::new(
            continue_from.unwrap_or(0),
        ));
        let (sender, mut receiver) =
            mpsc::channel::<SessionEvent>(PASSTHROUGH_EVENT_FORWARDER_CAPACITY);

        info!(
            %session_id,
            socket = %task_manager_socket,
            delivery = if prefer_direct { "direct_rest_socket" } else { "daemon" },
            "Starting passthrough structured-event forwarder"
        );

        let task = if prefer_direct {
            let socket_path = PathBuf::from(task_manager_socket);
            let stream = ipc_connect(&socket_path).await.with_context(|| {
                format!(
                    "connect direct task-manager socket {} for passthrough session {session_id}",
                    socket_path.display()
                )
            })?;
            let (_reader, mut writer) = tokio::io::split(stream);
            TaskManagerMessage::RegisterRunner(ah_core::task_manager_wire::RegisterRunnerPayload {
                session_id: session_id.as_bytes().to_vec(),
                runner_protocol_version:
                    ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
                last_event_seq: 0,
            })
            .write_to(&mut writer)
            .await
            .context("register direct passthrough event runner")?;
            let session_id = session_id.to_owned();
            let emitted = Arc::clone(&emitted);
            tokio::spawn(async move {
                'events: while let Some(event) = receiver.recv().await {
                    // A usage record's first-usage time, which its shipped SSZ
                    // layout drops, goes just before it in a carrier frame
                    // numbered `USAGE_TIMING_CARRIER_SEQ`, which a reader that
                    // predates it drops unread (the daemon as a duplicate, the
                    // REST executor as an event it cannot decode).
                    let carrier =
                        ah_core::task_manager_wire::SessionEventSeqPayload::usage_timing_carrier(
                            &event,
                        )
                        .map(TaskManagerMessage::SessionEventSeq);
                    for frame in
                        carrier.into_iter().chain([TaskManagerMessage::SessionEvent(event)])
                    {
                        if let Err(error) = frame.write_to(&mut writer).await {
                            warn!(%error, %session_id, "Direct passthrough event forwarding stopped");
                            break 'events;
                        }
                    }
                    emitted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            })
        } else {
            let mut client = open_daemon_session_client(session_id, daemon_unreachable_after);
            if let Some(last_emitted) = continue_from {
                client.continue_from(last_emitted);
            }
            let session_id = session_id.to_owned();
            let emitted = Arc::clone(&emitted);
            let mut account_handoff = ProducerAccountHandoff::from_environment(&session_id);
            tokio::spawn(async move {
                while let Some(event) = receiver.recv().await {
                    let pending = account_handoff.refresh(&event).await;
                    for (event, handoff) in PendingHandoff::in_order(pending, event) {
                        let what = match handoff {
                            Some(_) => "account handoff",
                            None => "queued passthrough event",
                        };
                        send_daemon_session_event_best_effort(&mut client, event, &emitted, what)
                            .await;
                        if let Some(handoff) = handoff {
                            account_handoff.numbered(handoff);
                        }
                    }
                }
                if let Err(error) = client.close().await {
                    warn!(
                        %error,
                        %session_id,
                        "Failed to flush queued daemon session events before close"
                    );
                }
            })
        };

        Ok(Self {
            sender,
            task,
            emitted,
        })
    }

    /// The last frame sequence this runner's uplink assigned.
    fn last_emitted_frame_seq(&self) -> u64 {
        self.emitted.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn send(&self, event: SessionEvent, description: &str) {
        if self.sender.send(event).await.is_err() {
            warn!(%description, "Passthrough structured-event forwarder is unavailable");
        }
    }

    fn sender(&self) -> mpsc::Sender<SessionEvent> {
        self.sender.clone()
    }

    async fn finish(self) {
        drop(self.sender);
        if let Err(error) = self.task.await {
            warn!(%error, "Passthrough structured-event forwarder task failed");
        }
    }
}

#[derive(Debug, Clone)]
enum RuntimeRootPinStatus {
    NotConfigured,
    Pinned,
    GcUnpinned { reason: String },
}

impl RuntimeRootPinStatus {
    fn as_manifest_status(&self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::Pinned => "pinned",
            Self::GcUnpinned { .. } => "gc_unpinned",
        }
    }

    fn manifest_reason(&self) -> Option<&str> {
        match self {
            Self::GcUnpinned { reason } => Some(reason.as_str()),
            Self::NotConfigured | Self::Pinned => None,
        }
    }
}

/// Removes the runner manifest and agent file this recorder placed at their
/// default path when it exits (`specs/Live-Upgrades.md` § Detecting a pending
/// upgrade). A manifest at a path `--runner-manifest` named is the caller's
/// and is left.
#[must_use]
pub struct RunnerFilesGuard {
    paths: Vec<PathBuf>,
    /// What the successor of a hand-over reads or settles again, and so stays
    /// when this runner hands the session over: this runner's own manifest and
    /// the session's agent file.
    kept_for_successor: Vec<PathBuf>,
}

impl RunnerFilesGuard {
    /// Leave the files where they are on this exit: the runner hands the
    /// session over, and its successor reads them
    /// (`specs/Live-Upgrades.md` § Stop and resume, step 5). Returns the files
    /// of this runner that its successor does not read (the claim of its own
    /// generation, the manifest of the generation before it): they are the old
    /// runner's to delete once the successor says `resumed`, or they leak at
    /// every hand-over after the first.
    pub fn hand_over(&mut self) -> Vec<PathBuf> {
        let kept = std::mem::take(&mut self.kept_for_successor);
        std::mem::take(&mut self.paths)
            .into_iter()
            .filter(|path| !kept.contains(path))
            .collect()
    }
}

impl Drop for RunnerFilesGuard {
    fn drop(&mut self) {
        for path in &self.paths {
            if let Err(error) = fs::remove_file(path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    warn!(path = %path.display(), %error, "could not remove a runner file");
                }
            }
        }
    }
}

/// The value the agent's environment gives `key`: the last `--env` entry
/// that sets it (as the child's environment applies them in order),
/// case-insensitively on Windows, else this process's own.
fn child_env_value(args: &RecordArgs, key: &str) -> Option<std::ffi::OsString> {
    let matches = |name: &str| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case(key)
        } else {
            name == key
        }
    };
    args.env_vars
        .iter()
        .rev()
        .find_map(|entry| entry.split_once('=').filter(|(name, _)| matches(name)))
        .map(|(_, value)| std::ffi::OsString::from(value))
        .or_else(|| env::var_os(key))
}

/// Settle where this runner's manifest and agent file go, before either is
/// written and before the agent starts (`specs/Live-Upgrades.md` § Detecting
/// a pending upgrade, `specs/Daemon-Hot-Upgrades.md` § Session Runner
/// Manifest):
///
/// - a recorded session (one with a session id) gets a manifest at the
///   default path when `--runner-manifest` names none;
/// - the session's agent file (in the runners directory, wherever the
///   manifest is) is named in the child's environment
///   ([`ah_agents::agent_record::AGENT_FILE_ENV`]), for the inner
///   `ah <agent>` launch that resolves the agent;
/// - when this runner spawns the agent itself (its command is not this `ah`),
///   it records the agent from the environment the agent will have.
///
/// Idempotent: [`execute`] settles and then may hand its arguments to
/// [`execute_with_passthrough_api`], which settles again.
pub fn settle_runner_files(args: &mut RecordArgs) -> Option<RunnerFilesGuard> {
    // Only a recorded session has a manifest and an agent file a daemon
    // looks for: by its session id, in the runners directory.
    let session_id = args.session_id.clone()?;
    let dir = ah_core::task_manager_wire::runner_manifests_dir();
    let default_manifest = dir.join(ah_core::task_manager_wire::runner_manifest_file_name(
        &session_id,
    ));
    let agent_file = ah_core::task_manager_wire::runner_agent_file_for_manifest(&default_manifest);
    let assignment = format!(
        "{}={}",
        ah_agents::agent_record::AGENT_FILE_ENV,
        agent_file.display()
    );
    if args.env_vars.contains(&assignment) {
        // Settled already, by the caller that handed these arguments on.
        return None;
    }
    if env::var_os(ah_agents::agent_record::AGENT_FILE_ENV).as_deref()
        == Some(agent_file.as_os_str())
    {
        // A runner nested inside this session's own runner: the files are
        // the outer runner's, and stay so.
        return None;
    }
    if let Err(error) = ah_agents::agent_record::create_owner_only_dir(&dir) {
        warn!(dir = %dir.display(), %error, "could not create the runner manifest directory");
        return None;
    }
    let mut placed = vec![agent_file.clone()];
    if args.runner_manifest.is_none() {
        placed.push(default_manifest.clone());
        args.runner_manifest = Some(default_manifest);
    } else if args.adoption.adopted.is_some() {
        // An adopting runner's generation manifest is this runner's own, at
        // the default directory, and goes when it exits.
        placed.extend(args.runner_manifest.clone());
        placed.extend(args.adoption.adopted.as_ref().map(|adopted| adopted.claim.clone()));
        // The generation before this one left its final manifest for this
        // runner to read; it goes with this runner's own.
        placed.extend(
            args.adoption.adopted.as_ref().map(|adopted| adopted.previous_manifest.clone()),
        );
    }
    // The claim the first launch in this runner's tree writes
    // ([`ah_agents::agent_record::record_this_launch`]); this runner writes
    // it itself when it spawns the agent.
    if let Err(error) = ah_agents::agent_record::create_claim(&agent_file) {
        warn!(path = %agent_file.display(), %error, "could not create the agent file");
    }
    args.env_vars.push(assignment);
    record_directly_spawned_agent(args, &agent_file);
    let mut kept_for_successor = vec![agent_file.clone()];
    kept_for_successor.extend(args.runner_manifest.clone());
    Some(RunnerFilesGuard {
        paths: placed,
        kept_for_successor,
    })
}

/// When this runner's command is the agent itself rather than an inner
/// `ah <agent>` launch, record the file it spawns, and what a new launch
/// would resolve from the environment the agent will have.
fn record_directly_spawned_agent(args: &RecordArgs, agent_file: &Path) {
    let path = child_env_value(args, "PATH");
    let spawned =
        ah_agents::binary_resolver::resolve_command_path_in(&args.command, path.as_deref());
    // An `ah` launcher (this executable, a wrapper or another build of it)
    // starts the agent itself and claims the record there
    // ([`ah_agents::agent_record::record_this_launch`]).
    if let Some(spawned) = &spawned {
        let named_ah = matches!(
            spawned.file_name().and_then(OsStr::to_str),
            Some("ah" | "ah.exe" | "agent-harbor" | "agent-harbor.exe")
        );
        let is_this_ah = match (spawned.canonicalize(), env::current_exe()) {
            (Ok(spawned), Ok(exe)) => exe.canonicalize().is_ok_and(|exe| exe == spawned),
            _ => false,
        };
        if named_ah || is_this_ah {
            return;
        }
    }
    let record = spawned.as_deref().and_then(|spawned| {
        let software = args
            .agent_software
            .as_deref()
            .and_then(|value| value.parse::<AgentSoftware>().ok())?;
        let resolution = ah_agents::binary_resolver::launch_resolution(software)?;
        let inputs = ah_agents::agent_record::ResolutionInputs {
            override_value: child_env_value(args, resolution.override_env_var),
            home: ah_core::resolve_real_user_home(),
            path: path.clone(),
        };
        ah_agents::agent_record::AgentRecord::resolve_spawned(
            software,
            inputs,
            Some(spawned),
            args.agent_version.clone(),
        )
    });
    let written = match record {
        Some(record) => record
            .write(agent_file)
            .inspect_err(|error| {
                warn!(path = %agent_file.display(), %error, "could not write the agent record");
            })
            .is_ok(),
        None => false,
    };
    if !written {
        // This runner spawns the agent and records nothing for it (no agent
        // software, nothing that resolves): the claim is closed, so no `ah`
        // the agent starts takes the session's file.
        debug!("no local agent executable to record");
        if let Err(error) = ah_agents::agent_record::close_claim(agent_file) {
            warn!(path = %agent_file.display(), %error, "could not close the agent file");
        }
    }
}

fn write_runner_manifest(args: &RecordArgs, pin_status: &RuntimeRootPinStatus) -> Result<()> {
    let Some(path) = args.runner_manifest.as_ref() else {
        return Ok(());
    };

    if let Some(parent) = path.parent().filter(|parent| !parent.is_dir()) {
        // Owner-only when this has to make it: the manifest names the launch
        // command line, and the hand-off beside it carries the environment.
        ah_agents::agent_record::create_owner_only_dir(parent)
            .with_context(|| format!("creating runner manifest directory {}", parent.display()))?;
    }

    let current_exe = std::env::current_exe().ok().map(|path| path.to_string_lossy().to_string());
    let runtime_root = std::env::var("AH_RUNTIME_ROOT")
        .or_else(|_| std::env::var("AH_RUNNER_PAYLOAD_ROOT"))
        .ok();
    let runtime_version = std::env::var("AH_RUNTIME_VERSION")
        .or_else(|_| std::env::var("AH_RUNNER_VERSION"))
        .or_else(|_| std::env::var("AH_DAEMON_PAYLOAD_VERSION"))
        .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string());
    let runner_protocol_version = std::env::var("AH_RUNNER_PROTOCOL_VERSION")
        .ok()
        .and_then(|raw| raw.parse::<u16>().ok())
        .unwrap_or(ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT);
    // The boot the pid and start time count in: a supervisor reading this
    // manifest after a host restart knows the process is gone.
    #[cfg(target_os = "linux")]
    let host_boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty());
    #[cfg(not(target_os = "linux"))]
    let host_boot_id: Option<String> = None;
    // Every field below is identity, path or version, never a secret (Agent
    // Session Supervision M4 deliverable 4, `specs/Daemon-Hot-Upgrades.md`
    // § Session Runner Manifest): the agent's arguments are redacted as a
    // launch capsule's are, so an inline key or token on the command line is
    // absent, and no environment value is written.
    let manifest = serde_json::json!({
        "schema": "agent-harbor.runner-manifest.v1",
        "pid": std::process::id(),
        // With the pid it names this process (where the platform has a start
        // time), so a reused pid is not mistaken for the runner.
        "process_start_ticks": ah_server::session_adoption::RecorderProcess::of(std::process::id())
            .start_ticks,
        "host_boot_id": host_boot_id,
        "session_id": args.session_id,
        // The supervised execution this runner serves, as the daemon's launch
        // handed it: written before the agent starts, so a daemon that lost
        // its memory validates a reconnecting runner against the obligation's
        // current epoch and published execution (§4 step 3).
        "execution_epoch": args.supervision.execution_epoch,
        "execution_id": args.supervision.execution_id,
        // A runner is a local process: it has no native or remote substrate
        // identity (a VM, container or provider job) of its own.
        "substrate": { "kind": "local_process" },
        "payload_version": runtime_version,
        "payload_root": runtime_root,
        "runner_protocol_version": runner_protocol_version,
        "executable": current_exe,
        "command": args.command,
        "args": ah_local_db::redact_launch_arguments(&args.args),
        "task_manager_socket": args.task_manager_socket,
        // The daemon's stable task-manager socket, the address the control
        // link reconnects to once `task_manager_socket` no longer answers
        // (Agent Session Supervision §4, operator decision 2026-12-06,
        // requirement 2); absent when the launch passed none.
        "daemon_socket": args.supervision.daemon_socket,
        "session_socket": args.session_socket,
        // The runner's generation, and whether it is still writing: a
        // replacement starts only once this one's manifest says `final`
        // (`specs/Live-Upgrades.md` § Stop and resume, step 5).
        "runner_generation": args.adoption.adopted.as_ref().map_or(1, |a| a.runner_generation),
        "state": "running",
        "adopted": args.adoption.adopted.as_ref().map(|adopted| serde_json::json!({
            "predecessor_manifest": adopted.predecessor_manifest,
            "resources": adopted.resources,
            "last_emitted_frame_seq": adopted.last_emitted_frame_seq,
        })),
        "runtime_root_pin": {
            "status": pin_status.as_manifest_status(),
            "reason": pin_status.manifest_reason(),
        },
        "agent_file": args.session_id.as_deref().map(ah_core::task_manager_wire::runner_agent_file),
        "started_at_unix_ms": chrono::Utc::now().timestamp_millis(),
    });

    // Owner-only: the manifest names the session's command line, prompt
    // included, and may sit in a shared `/tmp` fallback.
    ah_agents::agent_record::write_owner_only(path, &serde_json::to_vec_pretty(&manifest)?)
        .with_context(|| format!("publishing runner manifest {}", path.display()))?;
    Ok(())
}

/// Why this recorder cannot be replaced, if it cannot: what the handover
/// context finds, or that there is no context at all (no session socket or no
/// manifest to hand over).
fn stop_refusal_for(
    context: Option<&crate::runner_handover::HandoverContext>,
    host: &crate::runner_handover::HostFacts,
) -> Option<crate::runner_upgrade::StopRefusal> {
    match context {
        Some(context) => context.refusal(host),
        None => Some(crate::runner_upgrade::StopRefusal {
            reason: crate::runner_upgrade::ABORT_RESUME_UNSUPPORTED,
            detail: "this recording has no session socket or runner manifest to hand over".into(),
        }),
    }
}

/// Whether this process is a transient `ah-runner-*` user service, whose
/// successor must then be a unit of its own (`upgrade_stop::spawn_successor`).
fn runner_is_unit_hosted() -> bool {
    std::fs::read_to_string("/proc/self/cgroup")
        .is_ok_and(|text| crate::runner_handover::unit_hosted_from_cgroup(&text))
}

/// Whether this recording delivers its events on the task manager's socket
/// directly: `AH_TASK_MANAGER_DIRECT_SOCKET=1`, or the choice the runner it
/// replaces handed over.
pub fn direct_events_requested(args: &RecordArgs) -> bool {
    args.direct_events
        || std::env::var("AH_TASK_MANAGER_DIRECT_SOCKET")
            .ok()
            .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

mod gate;
pub mod overload_probe;
mod overload_resume_adoption;
mod overload_resume_driver;
mod overload_resume_notices;
pub mod runner_supervision;
mod session_containment;
mod upgrade_stop;
use self::upgrade_stop::*;
mod terminal_status;
pub use self::terminal_status::RecorderTerminalStatus;
mod login_rejected;
mod notification_reads;
use notification_reads::notification_reads_declaration;
mod passthrough_events;
use login_rejected::{login_rejected_at, login_rejections_of, session_event_from_login_rejected};
#[cfg(test)]
mod login_expired_tests;
use self::passthrough_events::*;
mod stop_signal_handover;
pub use self::stop_signal_handover::StopSignalHandover;
mod hand_over;
mod memory_shed;
mod memory_warning;
mod own_input;
use self::memory_shed::request_sheds;
use self::memory_warning::record_memory_warnings;
mod passthrough_questions;
use self::passthrough_questions::{bridge_questions, spawn_question_events};
use self::terminal_status::{RecorderStop, settle_terminal_status};

struct RuntimeRootLiveReferenceGuard {
    store: ah_activation_store::ActivationStore,
    reference_id: String,
}

impl Drop for RuntimeRootLiveReferenceGuard {
    fn drop(&mut self) {
        if let Err(error) = self.store.remove_live_reference(&self.reference_id) {
            warn!(
                reference_id = %self.reference_id,
                error = %error,
                "Failed to remove runner runtime-root live reference"
            );
        }
    }
}

fn pin_runner_runtime_root_if_configured(
    args: &RecordArgs,
) -> Result<Option<RuntimeRootLiveReferenceGuard>> {
    let Some(activation_store) = env::var_os("AH_ACTIVATION_STORE").map(PathBuf::from) else {
        return Ok(None);
    };
    let Some(runtime_root) = env::var_os("AH_RUNTIME_ROOT")
        .or_else(|| env::var_os("AH_RUNNER_PAYLOAD_ROOT"))
        .map(PathBuf::from)
    else {
        return Ok(None);
    };
    let activation_store = absolute_runtime_path(activation_store)?;
    let runtime_root = absolute_runtime_path(runtime_root)?;
    let runtime_gc_root = env::var_os("AH_RUNTIME_GC_ROOT")
        .map(PathBuf::from)
        .map(absolute_runtime_path)
        .transpose()?;
    let runtime_channel = env::var("AH_RUNTIME_ROOT_CHANNEL").unwrap_or_else(|_| "package".into());

    let reference_id = sanitized_live_reference_id(
        "runner",
        args.session_id.as_deref().unwrap_or("unknown-session"),
        std::process::id(),
    );
    let runner_protocol_version = env::var("AH_RUNNER_PROTOCOL_VERSION")
        .ok()
        .and_then(|raw| raw.parse::<u16>().ok())
        .unwrap_or(ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT);
    let runtime_version = env::var("AH_RUNTIME_VERSION")
        .or_else(|_| env::var("AH_RUNNER_VERSION"))
        .or_else(|_| env::var("AH_DAEMON_PAYLOAD_VERSION"))
        .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string());
    let mut metadata = BTreeMap::new();
    if let Some(session_id) = args.session_id.as_ref() {
        metadata.insert("session_id".to_string(), session_id.clone());
    }
    metadata.insert("runtime_version".to_string(), runtime_version);
    metadata.insert(
        "runner_protocol_version".to_string(),
        runner_protocol_version.to_string(),
    );
    // This process's start time (Linux), so a later reader can tell this
    // runner from a process that reuses its pid after it is killed
    // (`specs/Live-Upgrades.md` § Defects, "Stale runner references").
    if let Some(ticks) =
        ah_server::session_adoption::RecorderProcess::of(std::process::id()).start_ticks
    {
        metadata.insert(
            ah_server::session_adoption::RUNNER_PROCESS_START_TICKS.to_string(),
            ticks.to_string(),
        );
    }

    let store = ah_activation_store::ActivationStore::open(&activation_store)
        .with_context(|| format!("opening activation store {}", activation_store.display()))?;
    store
        .record_immutable_live_reference(ah_activation_store::ImmutableLiveReferenceRecord {
            reference_id: reference_id.clone(),
            kind: ah_activation_store::LiveReferenceKind::Runner,
            pid: std::process::id(),
            channel: runtime_channel,
            root: runtime_root,
            gc_root: runtime_gc_root,
            metadata,
        })
        .context("recording runner runtime-root live reference")?;
    Ok(Some(RuntimeRootLiveReferenceGuard {
        store,
        reference_id,
    }))
}

fn pin_runner_runtime_root_for_manifest(
    args: &RecordArgs,
) -> (Option<RuntimeRootLiveReferenceGuard>, RuntimeRootPinStatus) {
    let pinning_expected = env::var_os("AH_ACTIVATION_STORE").is_some()
        && (env::var_os("AH_RUNTIME_ROOT").is_some()
            || env::var_os("AH_RUNNER_PAYLOAD_ROOT").is_some());
    match pin_runner_runtime_root_if_configured(args) {
        Ok(Some(guard)) => (Some(guard), RuntimeRootPinStatus::Pinned),
        Ok(None) => (None, RuntimeRootPinStatus::NotConfigured),
        Err(error) => {
            warn!(%error, "Failed to pin runner runtime root; continuing unpinned");
            let status = if pinning_expected {
                RuntimeRootPinStatus::GcUnpinned {
                    reason: format!("{error:#}"),
                }
            } else {
                RuntimeRootPinStatus::NotConfigured
            };
            (None, status)
        }
    }
}

fn sanitized_live_reference_id(prefix: &str, stable_part: &str, pid: u32) -> String {
    let mut out = format!("{prefix}-");
    for ch in stable_part.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out.push('-');
    out.push_str(&pid.to_string());
    out
}

fn absolute_runtime_path(path: PathBuf) -> Result<PathBuf> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

/// A bounded live projection queue. The AHR writer remains the durable source
/// when a slow daemon cannot keep up. Dropped projections are counted and logged.
///
/// An event takes its sequence number when it is handed to [`Self::send`], not
/// when the worker reaches it: the number is the position in the stream the
/// daemon de-duplicates by, and the runner's final manifest must name every
/// number the stream has spent, including those of events still queued behind
/// one that is stalled on a slow daemon (`specs/Live-Upgrades.md` § Stop and
/// resume, step 5).
///
/// [`Self::send`] never waits for the daemon; at an account-handoff refresh
/// point (never a terminal byte) it waits at most `ROW_READ_TIMEOUT` for one
/// read of the session's row ([`ah_server::producer_account_handoff`]).
struct DaemonEventForwarder {
    tx: tokio::sync::mpsc::Sender<(u64, SessionEvent)>,
    worker: tokio::task::JoinHandle<()>,
    dropped: u64,
    /// The highest sequence number handed out: the `last_emitted_frame_seq` of
    /// the runner's final manifest. A projection dropped for backpressure
    /// leaves a gap in the numbers, which the daemon accepts.
    emitted: Arc<std::sync::atomic::AtomicU64>,
    /// How many events the queue accepted, and how many the worker has taken
    /// through its flush: [`Self::drain`] waits for the second to reach the
    /// first.
    accepted: Arc<std::sync::atomic::AtomicU64>,
    settled: Arc<std::sync::atomic::AtomicU64>,
    /// The session's account handoff, numbered into this stream (boxed: the
    /// forwarder travels by value).
    account_handoff: Box<ProducerAccountHandoff>,
}

impl DaemonEventForwarder {
    /// `continue_from`: the last sequence of the runner this one replaces.
    fn new(
        mut client: ah_server::recorder::DaemonSessionClient,
        continue_from: Option<u64>,
    ) -> Self {
        if let Some(last_emitted) = continue_from {
            client.continue_from(last_emitted);
        }
        let account_handoff = Box::new(ProducerAccountHandoff::from_environment(
            client.session_id(),
        ));
        let emitted = Arc::new(std::sync::atomic::AtomicU64::new(
            client.last_assigned_seq(),
        ));
        let accepted = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let settled = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let worker_settled = Arc::clone(&settled);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(u64, SessionEvent)>(1024);
        let worker = tokio::spawn(async move {
            while let Some((seq, event)) = rx.recv().await {
                client.enqueue_numbered(seq, event);
                // Retry the queued event before accepting another, keeping the
                // client's replay queue bounded too. This worker may wait on
                // the daemon; the PTY producer never does. close() bounds drain.
                if let Err(error) = client.flush_pending().await {
                    warn!(%error, "Daemon projection paused; retrying pending event");
                    loop {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        if client.flush_pending().await.is_ok() {
                            break;
                        }
                    }
                }
                worker_settled.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            let _ = tokio::time::timeout(Duration::from_secs(5), client.close()).await;
        });
        Self {
            tx,
            worker,
            dropped: 0,
            emitted,
            accepted,
            settled,
            account_handoff,
        }
    }

    /// Wait, up to five seconds, for the events already queued to have been
    /// sent to the daemon, so that the daemon holds what the manifest's last
    /// sequence says before the successor starts. The count itself does not
    /// wait: every queued event is numbered already.
    async fn drain(&self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while self.settled.load(std::sync::atomic::Ordering::SeqCst)
            < self.accepted.load(std::sync::atomic::Ordering::SeqCst)
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// The counter [`Self::new`] documents, readable after [`Self::close`].
    fn emitted_counter(&self) -> Arc<std::sync::atomic::AtomicU64> {
        Arc::clone(&self.emitted)
    }

    /// Number `event` and queue it, with the account handoff when it changed.
    fn send(&mut self, event: SessionEvent) {
        let pending = self.account_handoff.refresh_blocking(&event);
        for (event, handoff) in PendingHandoff::in_order(pending, event) {
            // A handoff dropped for backpressure is not counted as written.
            if self.queue(event) {
                if let Some(handoff) = handoff {
                    self.account_handoff.numbered(handoff);
                }
            }
        }
    }

    /// Number `event` and queue it for the worker; `false` when the queue was
    /// full and it was dropped (its number stays spent).
    fn queue(&mut self, event: SessionEvent) -> bool {
        let seq = self.emitted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if self.tx.try_send((seq, event)).is_err() {
            self.dropped += 1;
            if self.dropped.is_power_of_two() {
                warn!(
                    dropped = self.dropped,
                    "Daemon live projection backpressure; events remain in AHR"
                );
            }
            false
        } else {
            self.accepted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            true
        }
    }

    async fn close(self) -> Result<()> {
        drop(self.tx);
        let mut worker = self.worker;
        if tokio::time::timeout(Duration::from_secs(6), &mut worker).await.is_err() {
            worker.abort();
            let _ = worker.await;
            warn!("Daemon projection drain timed out");
        }
        Ok(())
    }
}

/// A destination for the structured `SessionEvent`s the recorder emits besides
/// the AHR (which `write_session_event_record` writes).
trait SessionEventSink {
    /// Send `event` to every destination: the daemon and the live view.
    fn deliver(&mut self, event: SessionEvent);
    /// Send `event` to the live view only (and the recorder's own fold behind
    /// it), not to the daemon. A sink with no live view does nothing.
    fn show(&mut self, _event: SessionEvent) {}
}

impl SessionEventSink for Option<DaemonEventForwarder> {
    fn deliver(&mut self, event: SessionEvent) {
        if let Some(client) = self {
            client.send(event);
        }
    }
}

/// The recorder's structured-event fan-out: the daemon projection, when one is
/// connected, and the live viewer's Agent Activity view, when the viewer runs
/// (`specs/ah-agent-record.md` §6.0.2: the hidden Activity model keeps
/// ingesting the structured stream). The live-view channel is unbounded and
/// created before the first event, so events emitted before the viewer exists
/// are buffered and the Activity view catches up from them.
struct RecorderEventSinks {
    daemon: Option<DaemonEventForwarder>,
    live_view: Option<mpsc::UnboundedSender<SessionEvent>>,
    /// The session's prevented-halts count, folded once here — the recorder is
    /// the process that hosts the session and sees every event it records, so
    /// this is where `specs/Prevented-Halts-Metric.md` PHM-AREQ1 puts the one
    /// computation for a locally-hosted session.
    ///
    /// Its publication goes to the live view only, not to the daemon: the
    /// count is derived state, never part of the durable timeline, and a
    /// daemon serving this session computes and publishes its own on the
    /// stream it serves (the counterpart in
    /// `ah_rest_server::handlers::sessions::build_session_event_sse`).
    prevented_halts: ah_analytics::SessionPreventedHalts,
}

impl SessionEventSink for RecorderEventSinks {
    fn deliver(&mut self, event: SessionEvent) {
        self.show(event.clone());
        self.daemon.deliver(event);
    }

    fn show(&mut self, event: SessionEvent) {
        // Publish the count the event moved, immediately after it, so the
        // viewer's indicator is live and never trails the episode that
        // changed it.
        let publication = self.prevented_halts.publish_after(&event);
        if let Some(tx) = &self.live_view {
            // A closed receiver means the viewer is gone; nothing to tell it.
            if tx.send(event).is_err() {
                self.live_view = None;
            }
        }
        if let Some(publication) = publication {
            if let Some(tx) = &self.live_view {
                if tx.send(publication).is_err() {
                    self.live_view = None;
                }
            }
        }
    }
}

async fn send_sse_event(sink: &mut impl SessionEventSink, event: SessionEvent) -> Result<()> {
    sink.deliver(event);
    Ok(())
}

#[cfg(test)]
mod prevented_halts_publication_tests {
    //! The recorder's prevented-halts publication
    //! (`specs/Prevented-Halts-Metric.md` PHM-AREQ1): the recorder is the
    //! process that hosts a local session, so it is where the count is
    //! computed — once, by `ah_analytics::SessionPreventedHalts` — and
    //! published to the viewer it hosts.
    //!
    //! Layer: the real [`RecorderEventSinks`] fan-out, fed the real contract
    //! events the source subsystems record, with the live view's own
    //! unbounded channel on the other end. Nothing is mocked: the daemon
    //! side is simply absent (`daemon: None`), as it is when `ah agent
    //! record` runs without a daemon.

    use super::*;

    /// A sink whose live view is an unbounded channel, and its receiver.
    fn sinks(session_id: &str) -> (RecorderEventSinks, mpsc::UnboundedReceiver<SessionEvent>) {
        let (tx, rx) = mpsc::unbounded_channel::<SessionEvent>();
        (
            RecorderEventSinks {
                daemon: None,
                live_view: Some(tx),
                prevented_halts: ah_analytics::SessionPreventedHalts::new(session_id.to_string()),
            },
            rx,
        )
    }

    /// Every publication the live view received, in order.
    fn published(rx: &mut mpsc::UnboundedReceiver<SessionEvent>) -> Vec<u64> {
        let mut counts = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let SessionEvent::PreventedHalts(publication) = event {
                counts.push(publication.count);
            }
        }
        counts
    }

    #[test]
    fn the_recorder_publishes_the_count_after_the_episode_that_moved_it() {
        let (mut sinks, mut rx) = sinks("sess-record-1");
        sinks.deliver(SessionEvent::anti_halting_resume_confirmed(
            "iv-1",
            "interactive",
            10,
        ));
        assert_eq!(published(&mut rx), vec![1]);
    }

    #[test]
    fn an_episode_retried_stays_one_two_distinct_episodes_give_two() {
        let (mut sinks, mut rx) = sinks("sess-record-2");
        // One stall incident whose intervention was recorded twice.
        sinks.deliver(SessionEvent::anti_halting_resume_confirmed(
            "iv-1",
            "interactive",
            10,
        ));
        sinks.deliver(SessionEvent::anti_halting_resume_confirmed(
            "iv-1",
            "interactive",
            11,
        ));
        // A second, distinct incident.
        sinks.deliver(SessionEvent::anti_halting_resume_confirmed(
            "iv-2", "deadlock", 12,
        ));
        // The dedup lives in the host: the retry publishes nothing at all,
        // rather than republishing the same number.
        assert_eq!(published(&mut rx), vec![1, 2]);
    }

    #[test]
    fn events_that_are_not_prevented_halts_publish_nothing() {
        let (mut sinks, mut rx) = sinks("sess-record-3");
        sinks.deliver(SessionEvent::status(
            ah_rest_api_contract::SessionStatus::Running,
            1,
        ));
        // A human-answered resume is a halt that happened, not one prevented.
        sinks.deliver(SessionEvent::session_resumed(
            ah_rest_api_contract::SessionDeliverer::Human,
            2,
        ));
        assert_eq!(published(&mut rx), Vec::<u64>::new());
    }

    #[test]
    fn the_publication_follows_the_event_it_was_derived_from() {
        let (mut sinks, mut rx) = sinks("sess-record-4");
        sinks.deliver(SessionEvent::anti_halting_resume_confirmed(
            "iv-1",
            "interactive",
            10,
        ));
        let first = rx.try_recv().expect("the source event");
        assert!(matches!(first, SessionEvent::AntiHaltingResumeConfirmed(_)));
        let second = rx.try_recv().expect("its publication");
        assert_eq!(
            second,
            SessionEvent::prevented_halts(
                vec![ah_rest_api_contract::SessionPreventedHaltLeafCount::new(
                    "stall.interactive",
                    1
                )],
                10
            )
        );
    }
}

/// Applies the agent's hook boundary (turn ended, or prompt resumed) to the
/// session's record and returns what the state feed emits for it (nothing
/// without a feed). The boundary is the turn signal of every agent: the
/// checkpoint needs `turn = ended` for those without the ledger too.
fn apply_hook_boundary(
    feed: Option<&mut SessionStateFeed>,
    activity: &mut ah_agent_activity::ActivityTracker,
    awaiting_input: bool,
    now_ms: u64,
) -> Vec<SessionEvent> {
    let signal = if awaiting_input {
        ah_agent_activity::Signal::ParkedAt {
            kind: ah_agent_activity::ParkKind::TurnEnded,
            at_ms: now_ms,
        }
    } else {
        ah_agent_activity::Signal::TurnStarted
    };
    match feed {
        Some(feed) => feed.step(activity, |_, _| vec![signal]),
        None => {
            activity.apply(signal);
            Vec::new()
        }
    }
}

/// One look at the session's record for the checkpoint (LU-M5), once a second:
/// the screen is a generic signal of the record's `ui`, then the checkpoint
/// report goes out if the blockers changed or its heartbeat is due.
///
/// While the turn runs the turn already blocks, and reading the screen then
/// would overwrite a question a park recorded with a weaker reading, so the
/// screen is read only between turns.
fn checkpoint_look(
    activity: &mut ah_agent_activity::ActivityTracker,
    publisher: &mut ah_agent_activity::CheckpointPublisher,
    snapshots: &mut ah_agent_activity::SnapshotPublisher,
    screen: &str,
    prompt: (&str, ah_agent_activity::PromptFrame),
    question_on_screen: bool,
    now_ms: u64,
) -> Vec<SessionEvent> {
    if activity.record().turn != ah_agent_activity::Turn::Running {
        activity.apply(ah_agent_activity::Signal::Screen(
            ah_agent_activity::classify_screen(screen, prompt.0, prompt.1, question_on_screen),
        ));
    }
    let mut events = checkpoint_events(publisher, activity, now_ms);
    // The record is kept for an unplanned restart, whose capture is built from
    // the last one written (Live-Upgrades.md § The restart capture).
    events.extend(snapshots.observe(activity, now_ms).map(|snapshot| {
        SessionEvent::session_activity_observation(
            ah_agent_activity::SNAPSHOT_EVENT,
            snapshot,
            now_ms,
        )
    }));
    events
}

/// The `session.activity.checkpoint` event for `tracker`, when its checkpoint
/// blockers changed since `publisher` last looked (LU-M5). Runs for every agent:
/// the daemon that decides an upgrade reads only the runner's events.
fn checkpoint_events(
    publisher: &mut ah_agent_activity::CheckpointPublisher,
    tracker: &ah_agent_activity::ActivityTracker,
    now_ms: u64,
) -> Vec<SessionEvent> {
    publisher
        .observe(tracker, now_ms)
        .map(|payload| {
            SessionEvent::session_activity_observation(
                ah_agent_activity::CHECKPOINT_EVENT,
                payload.to_string(),
                now_ms,
            )
        })
        .into_iter()
        .collect()
}

/// Records and sends what the session's state feed emitted, in order (the
/// native recorder; NI-M3).
fn emit_state_feed_events(
    session: &RecordingSession,
    agent_event_idx: &mut u32,
    sink: &mut impl SessionEventSink,
    emitted: Vec<SessionEvent>,
) {
    for event in emitted {
        if let Err(error) =
            write_session_event_record(session, &event, *agent_event_idx, EVENT_TAG_AGENT_MESSAGE)
        {
            warn!(%error, "Failed to record the session's activity state");
        }
        *agent_event_idx = agent_event_idx.saturating_add(1);
        if !is_recording_only(&event) {
            sink.deliver(event);
        }
    }
}

/// Records and sends what the native-TUI question pipe emitted, in order, and
/// applies each event's activity signals ([`signals_for_pipe_event`]: a
/// question keeps the turn open, a resume closes the question and reopens the
/// turn) to the session's record and state feed (the native recorder; NI-M3).
///
/// Both of the pipe's settle paths, the debounced one and the safety tick, go
/// through here, so a question parks the session's published state whichever
/// path recognized it. The events are recorded as well as sent: a live
/// session's detail view replays the recorder's own recording, and a park only
/// the daemon's copy held read as no park there.
fn emit_question_pipe_events(
    session: &RecordingSession,
    agent_event_idx: &mut u32,
    sink: &mut impl SessionEventSink,
    state_feed: Option<&mut SessionStateFeed>,
    activity: &mut ah_agent_activity::ActivityTracker,
    emitted: Vec<SessionEvent>,
) {
    let mut state_feed = state_feed;
    for event in emitted {
        debug!(?event, "native-TUI question pipe emitting lifecycle event");
        let signals = signals_for_pipe_event(&event, activity);
        if let Err(error) =
            write_session_event_record(session, &event, *agent_event_idx, EVENT_TAG_AGENT_MESSAGE)
        {
            warn!(%error, "Failed to record a native-TUI question event");
        }
        *agent_event_idx = agent_event_idx.saturating_add(1);
        sink.deliver(event);
        if !signals.is_empty() {
            match state_feed.as_deref_mut() {
                Some(feed) => {
                    let published = feed.step(activity, |_, _| signals);
                    emit_state_feed_events(session, agent_event_idx, sink, published);
                }
                None => {
                    for signal in signals {
                        activity.apply(signal);
                    }
                }
            }
        }
    }
}

/// Build the byte payload to forward pasted text to an agent's PTY.
///
/// If the agent has enabled bracketed paste mode (`ESC[?2004h`), the text is
/// wrapped in `ESC[200~` / `ESC[201~` markers so the agent receives it as a
/// single paste event. Otherwise, the raw text bytes are sent directly.
///
/// The pre-allocated capacity accounts for the two 6-byte markers (12 bytes
/// total) when bracketed mode is active.
fn build_paste_payload(text: &str, bracketed: bool) -> Vec<u8> {
    let mut payload = Vec::with_capacity(text.len() + if bracketed { 12 } else { 0 });
    if bracketed {
        payload.extend_from_slice(b"\x1b[200~");
    }
    payload.extend_from_slice(text.as_bytes());
    if bracketed {
        payload.extend_from_slice(b"\x1b[201~");
    }
    payload
}

/// Where one `TaskManagerMessage::InjectInput` reaching this recorder came
/// from, as the recorder's **own** channel carries it.
///
/// The wire frame cannot say: `TaskManagerMessage::InjectInput(Vec<u8>)`
/// (`ah_core::task_manager_wire`) is bare bytes, and the same frame is sent
/// by a person typing in the WebUI terminal
/// (`ah_rest_server::handlers::sessions`' terminal WebSocket), a person
/// typing into `ah attach` (`FollowerToServer::Keystrokes`), a person's
/// stdin in a sandboxed launch (`ah_cli::sandbox`), **and** by Agent
/// Harbor's own ACP `terminal/write` and task-manager steering. So the
/// origin is attached here, where the recorder's local producers are
/// distinguishable, rather than guessed from the bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectedInputOrigin {
    /// A frame that arrived over the session socket or the task-manager
    /// control link. **Indistinguishable**: it is a human at a WebUI
    /// terminal or an `ah attach` as often as it is Agent Harbor steering.
    ///
    /// Counted as a human for the silence rule, which is the safe direction:
    /// a wrong "attended" only suppresses an alarm, while a wrong
    /// "unattended" pages someone who is sitting right there typing. It also
    /// costs almost nothing when it is wrong, because Agent Harbor's own
    /// injection makes the agent send an LLM request, and that request
    /// closes the silent period anyway.
    Remote,
    /// A frame this recorder produced itself: `--initial-input` replay. Not
    /// a human, and known not to be, because nothing outside this process
    /// can produce it.
    OwnReplay,
    /// The resume prompt this recorder types into a session a provider
    /// overload stopped, and its submit key (HD-AREQ6,
    /// `record::overload_resume_driver`). Agent Harbor's own, like
    /// [`Self::OwnReplay`]: it neither makes the session attended nor ends
    /// the overload-resume episode as a human's input would.
    OverloadResume,
}

impl InjectedInputOrigin {
    fn source(self) -> OperatorInputSource {
        match self {
            InjectedInputOrigin::Remote => OperatorInputSource::Human,
            InjectedInputOrigin::OwnReplay | InjectedInputOrigin::OverloadResume => {
                OperatorInputSource::AgentHarbor
            }
        }
    }
}

/// One frame on the recorder's injected-input channel.
pub type InjectedInput = (InjectedInputOrigin, Vec<u8>);

/// Who sent input to the agent's PTY through [`write_operator_input`].
///
/// Every caller states this, because a decision turns on it and the bytes
/// themselves do not say: a `[0x03]` Agent Harbor's dashboard sent and one a
/// person pressed are identical on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OperatorInputSource {
    /// A person, at the terminal: a keystroke, a paste, a mouse scroll
    /// translated to keys, a forwarded Ctrl-C. This is "the recorder's input
    /// stream" that `specs/Halt-Discovery.md` § "Session silence detection"
    /// makes the source of truth for whether a session is attended.
    Human,
    /// Agent Harbor itself: the `--initial-input` replay this recorder
    /// performs, and the TUI injector's own notices. It is written to the
    /// PTY like a person's input, but a session nobody is watching does not
    /// become attended because Agent Harbor typed into it.
    ///
    /// Only a producer the recorder can **prove** is its own is labelled
    /// this way; anything arriving from outside the process is
    /// [`InjectedInputOrigin::Remote`] and counts as a human.
    AgentHarbor,
}

/// Write input the operator (or anyone but Agent Harbor's TUI injector) sent
/// to the agent's PTY, through TUI injection's composer model (Agent
/// Notification Channel M6): every byte is observed, so the injector never
/// types into a composition, and input that arrives while an injected notice
/// waits for its submit key is held and written right after it.
///
/// A [`OperatorInputSource::Human`] write also stamps `attended`, the
/// session's "a human typed at T" clock (HD-AREQ2). This is the single live
/// chokepoint for input that is not Agent Harbor's own TUI injection, and so
/// the place the recorder's input stream is observed from.
///
/// **Why a timestamp and not an AHR `RecInput` record.** `RecInput`
/// (`ah_recorder::format`) is the AHR's raw input record, and writing it here
/// would be the higher-fidelity reading of "the recorder's input stream" —
/// but nothing writes it today (`PtyRecorderConfig::capture_input` defaults
/// to false and is marked "not implemented in MVP"), and starting to would
/// put every keystroke a person types — a password typed at a `sudo` or
/// login prompt among them — into a long-lived session record. That is what
/// the AHR's credential rules exist to keep out, and turning raw input
/// capture on is not a decision a detection feature gets to make. The
/// silence rule needs *when* a human typed, not *what* they typed, so it
/// takes the timestamp. If `capture_input` is ever implemented it belongs at
/// this same call, and the clock moves with it.
fn write_operator_input(
    session: &mut RecordingSession,
    tui_injection: &mut crate::notification_inject::TuiInjectionHost,
    attended: &std::sync::atomic::AtomicU64,
    source: OperatorInputSource,
    bytes: &[u8],
) {
    if let Some(bytes) = observe_operator_input(tui_injection, attended, source, bytes) {
        write_agent_input(session, bytes);
    }
}

/// The bytes of the keys one burst of terminal input forwards to the agent,
/// written to its PTY in one write (`specs/ah-agent-record.md` §4.1 "Input
/// keeps the pieces the terminal sent").
///
/// Agents tell typing from a paste by how their input arrives. Claude Code
/// takes a read of several characters that holds a carriage return for a
/// paste and inserts the return as a line break, so a relay that wrote one
/// write per key let the Enter typed after a note reach the agent in the
/// same read as the note's tail. Collecting a burst's keys and writing them
/// together gives the agent the pieces the terminal itself was given.
#[derive(Debug, Default)]
struct OperatorKeyBurst {
    bytes: Vec<u8>,
}

impl OperatorKeyBurst {
    /// Add a forwarded key's bytes after those already collected.
    fn push(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    /// Everything collected, in order, leaving the burst empty; `None` when
    /// nothing was.
    fn take(&mut self) -> Option<Vec<u8>> {
        (!self.bytes.is_empty()).then(|| std::mem::take(&mut self.bytes))
    }
}

/// Write the keys collected in `burst` to the agent as the operator's input,
/// in one write. Called before any non-key event is handled (a paste, a
/// mouse event, a resize), before the recorder closes or launches a task
/// from the instruction overlay, and when the burst ends, so input keeps its
/// order.
fn flush_operator_keys(
    session: &mut RecordingSession,
    tui_injection: &mut crate::notification_inject::TuiInjectionHost,
    attended: &std::sync::atomic::AtomicU64,
    burst: &mut OperatorKeyBurst,
) {
    if let Some(bytes) = burst.take() {
        trace!(bytes = bytes.len(), "Writing a burst of key input to PTY");
        write_operator_input(
            session,
            tui_injection,
            attended,
            OperatorInputSource::Human,
            &bytes,
        );
    }
}

#[cfg(test)]
mod operator_key_burst_tests {
    use super::OperatorKeyBurst;

    /// The keys of a burst come out as one write, in the order they were
    /// typed: a note, then the Enter typed with it (§4.1).
    #[test]
    fn a_burst_is_written_whole_and_in_order() {
        let mut burst = OperatorKeyBurst::default();
        for key in [&b"n"[..], b"o", b"\n", b"t", b"e", b"\x1b[A", b"\r"] {
            burst.push(key);
        }
        assert_eq!(burst.take().as_deref(), Some(&b"no\nte\x1b[A\r"[..]));
    }

    /// Taking empties the burst, so the next burst starts fresh and a flush
    /// with nothing collected writes nothing (not an empty write).
    #[test]
    fn an_empty_burst_writes_nothing() {
        let mut burst = OperatorKeyBurst::default();
        assert_eq!(burst.take(), None);
        burst.push(b"a");
        assert_eq!(burst.take().as_deref(), Some(&b"a"[..]));
        assert_eq!(burst.take(), None);
        burst.push(b"");
        assert_eq!(burst.take(), None, "a key with no bytes adds nothing");
    }
}

/// The most events one burst of terminal input hands the recorder's loop.
/// A burst ends sooner when no more input is waiting; the cap only keeps a
/// terminal that never stops sending from holding the loop on one burst.
const MAX_INPUT_BURST_EVENTS: usize = 4096;

/// Read the next burst of terminal input: block for one event, then take
/// every event already waiting, without blocking again
/// (<https://docs.rs/crossterm/latest/crossterm/event/fn.poll.html> with a
/// zero timeout), up to [`MAX_INPUT_BURST_EVENTS`]. Input the terminal
/// delivered together (a typed note) is therefore one burst, and the loop
/// can forward its keys in one write.
///
/// A failure after the first event ends the burst without losing the
/// events already read; a terminal that keeps failing fails the next call's
/// blocking read, which ends the reader.
fn read_input_burst() -> std::io::Result<Vec<Event>> {
    let mut events = vec![crossterm::event::read()?];
    while events.len() < MAX_INPUT_BURST_EVENTS {
        match crossterm::event::poll(std::time::Duration::ZERO) {
            Ok(true) => match crossterm::event::read() {
                Ok(event) => events.push(event),
                Err(error) => {
                    debug!(%error, "terminal read failed mid-burst; ending the burst");
                    break;
                }
            },
            Ok(false) => break,
            Err(error) => {
                debug!(%error, "terminal poll failed mid-burst; ending the burst");
                break;
            }
        }
    }
    Ok(events)
}

/// Send the answers for delivered prompts the TUI injection host holds up the
/// recorder's control link, as `PromptDeliveryAck`
/// (`specs/Session-Lifecycle.md` § Unified Delivery). With no link there is
/// nobody to answer: the answers are dropped, as no prompt can have arrived.
fn send_prompt_acks(
    tui_injection: &mut crate::notification_inject::TuiInjectionHost,
    link: Option<&crate::recorder_control_link::RecorderControlLink>,
) {
    use crate::notification_inject::PromptOutcome;
    use ah_core::task_manager_wire::{
        PROMPT_ACK_AMBIGUOUS, PROMPT_ACK_DELIVERED, PROMPT_ACK_NOT_DELIVERED, PROMPT_ACK_PROCESSED,
        PROMPT_ACK_UNCONFIRMED, PromptDeliveryAckPayload,
    };
    for ack in tui_injection.take_prompt_acks() {
        // The launch's own prompt is no operation of the server's: its
        // answer is this recording's to log (`specs/Configuration.md` § "The
        // launch prompt of an `assembly` launch").
        if ack.operation_id == crate::notification_inject::LAUNCH_PROMPT_OPERATION_ID {
            log_launch_prompt_outcome(&ack.outcome);
            continue;
        }
        let Some(link) = link else {
            continue;
        };
        let (accepted, detail) = match ack.outcome {
            PromptOutcome::Delivered => (PROMPT_ACK_DELIVERED, String::new()),
            PromptOutcome::NotDelivered(why) => (PROMPT_ACK_NOT_DELIVERED, why),
            PromptOutcome::Ambiguous(why) => (PROMPT_ACK_AMBIGUOUS, why),
            PromptOutcome::Processed => (PROMPT_ACK_PROCESSED, String::new()),
            PromptOutcome::Unconfirmed => (PROMPT_ACK_UNCONFIRMED, String::new()),
        };
        // Never dropped: a lost answer leaves the server holding the
        // operation, and every later message to the session behind it.
        link.queue_frame(TaskManagerMessage::PromptDeliveryAck(
            PromptDeliveryAckPayload {
                operation_id: ack.operation_id.into_bytes(),
                accepted,
                detail: detail.into_bytes(),
            },
        ));
    }
}

/// Log what became of the launch prompt the recorder typed into the agent
/// ([`crate::notification_inject::TuiInjectionHost::enqueue_launch_prompt`]).
/// A prompt that was never typed, or whose submit is not confirmed, is a
/// warning: the person who launched the session has to type it again.
fn log_launch_prompt_outcome(outcome: &crate::notification_inject::PromptOutcome) {
    use crate::notification_inject::PromptOutcome;
    match outcome {
        PromptOutcome::Delivered | PromptOutcome::Processed | PromptOutcome::Unconfirmed => info!(
            component = "ah-tui",
            operation = "launch_prompt",
            ?outcome,
            "the launch prompt was typed into the agent as a user message of its own"
        ),
        PromptOutcome::NotDelivered(reason) => warn!(
            component = "ah-tui",
            operation = "launch_prompt",
            %reason,
            "the launch prompt was not typed into the agent; it has to be typed again"
        ),
        PromptOutcome::Ambiguous(reason) => warn!(
            component = "ah-tui",
            operation = "launch_prompt",
            %reason,
            "the launch prompt was pasted into the agent, and its submit is not confirmed"
        ),
    }
}

/// The half of [`write_operator_input`] that does not need a PTY: stamp the
/// attended clock, then run the composer model and say what to write.
///
/// Split out so the seam has a test. Everything that decides whether a
/// session counts as attended happens here, and the only thing the caller
/// adds is the write itself.
fn observe_operator_input<'a>(
    tui_injection: &mut crate::notification_inject::TuiInjectionHost,
    attended: &std::sync::atomic::AtomicU64,
    source: OperatorInputSource,
    bytes: &'a [u8],
) -> Option<&'a [u8]> {
    if source == OperatorInputSource::Human && !bytes.is_empty() {
        note_human_attention(attended);
    }
    tui_injection.operator_input(bytes, std::time::Instant::now())
}

/// Write `bytes` to the agent's PTY. The PTY's writer queues them whole and
/// in order for an agent that is not reading yet
/// (`specs/ah-agent-record.md` § "Relay guarantees"); a write fails only
/// when that queue is full or the agent's PTY has closed. The footer reports
/// a full queue; the queue logs when it starts refusing.
fn write_agent_input(session: &mut RecordingSession, bytes: &[u8]) {
    if let Err(error) = session.write_input(bytes) {
        debug!(%error, bytes = bytes.len(), "input refused by the agent's PTY");
    }
}

/// The half of writing an injected frame ([`own_input::OwnInput::type_frame`])
/// that does not need a PTY: decide who sent the frame and stamp attendance
/// accordingly.
///
/// This is the decision B1 got wrong, in a function a test can call.
fn observe_injected_input<'a>(
    tui_injection: &mut crate::notification_inject::TuiInjectionHost,
    attended: &std::sync::atomic::AtomicU64,
    origin: InjectedInputOrigin,
    bytes: &'a [u8],
) -> Option<&'a [u8]> {
    // The origin the recorder's own channel carries
    // ([`InjectedInputOrigin`]); the wire frame cannot say.
    observe_operator_input(tui_injection, attended, origin.source(), bytes)
}

/// An answer for the parked native-TUI question, and who gave it: a human
/// (`DeliverQuestionAnswer`) or the Manager (`DeliverManagerQuestionAnswer`).
pub(crate) type QuestionAnswer = (ah_rest_api_contract::SessionDeliverer, Vec<u8>);

/// A human answered a question this session parked (Agent Question
/// Automation M14): the session is attended, whatever the question pipe
/// then does with the answer.
///
/// The decision half of the `tm_answer_rx` select arm, for the same reason
/// as [`observe_injected_input`]: B2 was this call being absent.
fn observe_question_answer(attended: &std::sync::atomic::AtomicU64, answer: &[u8]) -> String {
    note_human_attention(attended);
    String::from_utf8_lossy(answer).to_string()
}

/// Record that a human just attended this session (HD-AREQ2).
///
/// Wall-clock, because it is compared against a turn end the **proxy**
/// measured; see [`RecorderSilencePolicy::human_typed_after_turn_end`] for
/// how the two clocks are reconciled.
fn note_human_attention(attended: &std::sync::atomic::AtomicU64) {
    attended.store(ah_recorder::now_ns(), std::sync::atomic::Ordering::Release);
}

/// What the TUI injection gate reads off the agent's terminal: bracketed-paste
/// mode, and whether a question, an approval or a data-consent dialog is on its
/// screen once the output it has already sent is taken in.
fn tui_injection_screen_facts(
    session: &mut RecordingSession,
    question_pipe: Option<&crate::native_tui_question_pipe::RecorderQuestionPipe>,
    declaration: Option<&ah_agent_activity::LiveUpgradeDeclaration>,
) -> crate::notification_inject::ScreenFacts {
    crate::notification_inject::ScreenFacts {
        bracketed_paste: session.term_features().bracketed_paste_2004,
        question_on_screen: !crate::native_tui_question_pipe::ConsentLook::take(
            question_pipe,
            session,
        )
        .is_clear()
            || question_pipe
                .is_some_and(|pipe| pipe.question_on_screen_after(session.queued_events())),
        composer: composer_on_screen(session, declaration),
    }
}

/// The agent's composer as its screen shows it, read by its declaration the
/// way a live upgrade's safe checkpoint reads it ([`composer_reading`]: a dim
/// suggestion in an empty composer reads as empty). With no declaration, or a
/// screen it cannot read whole, the screen says nothing.
fn composer_on_screen(
    session: &RecordingSession,
    declaration: Option<&ah_agent_activity::LiveUpgradeDeclaration>,
) -> crate::notification_inject::ComposerOnScreen {
    use crate::notification_inject::ComposerOnScreen;
    let Some(declaration) = declaration else {
        return ComposerOnScreen::Unknown;
    };
    composer_on_screen_text(declaration, &session.visible_texts())
}

/// [`composer_on_screen`] for a screen's texts already taken.
fn composer_on_screen_text(
    declaration: &ah_agent_activity::LiveUpgradeDeclaration,
    screen: &ah_recorder::screen_snapshot::ScreenText,
) -> crate::notification_inject::ComposerOnScreen {
    use crate::notification_inject::ComposerOnScreen;
    match composer_reading(Some(declaration), Some(screen)) {
        ah_agent_activity::Draft::Empty => ComposerOnScreen::Empty,
        ah_agent_activity::Draft::Text(_) => ComposerOnScreen::Text,
        ah_agent_activity::Draft::Unreadable => ComposerOnScreen::Unknown,
    }
}

#[cfg(test)]
mod composer_on_screen_tests {
    use super::composer_on_screen_text;
    use crate::notification_inject::ComposerOnScreen;
    use ah_recorder::screen_snapshot::ScreenText;

    const RULE: &str = "────────────────────────────────────────";

    fn screen(plain: &[&str], undimmed: &[&str]) -> ScreenText {
        ScreenText {
            plain: plain.join("\n"),
            undimmed: undimmed.join("\n"),
        }
    }

    /// The gate's screen reading (`specs/Agent-Notification-Channel.md`
    /// § TUI injection, "The operator is not composing"): a draft the
    /// keystroke model never saw, such as one restored after a resume, holds
    /// injections back, and Claude Code's dim suggested prompt in an empty
    /// composer does not, or an idle session would hold its notices and
    /// prompts for ever.
    #[test]
    fn a_restored_draft_holds_and_a_dim_suggestion_does_not() {
        let claude = ah_agent_activity::declaration_for("claude-code").expect("claude-code");
        let restored = ["❯ fix the flaky test", RULE, "  ? for shortcuts"];
        let restored = [&[RULE][..], &restored[..]].concat();
        assert_eq!(
            composer_on_screen_text(claude, &screen(&restored, &restored)),
            ComposerOnScreen::Text,
            "a restored draft is text in the composer"
        );
        let ghost = [
            RULE,
            "❯ Try \"refactor the auth module\"",
            RULE,
            "  ? for shortcuts",
        ];
        let ghost_undimmed = [RULE, "❯", RULE, "  ? for shortcuts"];
        assert_eq!(
            composer_on_screen_text(claude, &screen(&ghost, &ghost_undimmed)),
            ComposerOnScreen::Empty,
            "a dim suggestion is not typed text"
        );
        let empty = [RULE, "❯", RULE, "  ? for shortcuts"];
        assert_eq!(
            composer_on_screen_text(claude, &screen(&empty, &empty)),
            ComposerOnScreen::Empty
        );
    }

    /// Grok's boxed composer as the gate reads it after the folder-trust
    /// dialog was answered and the preamble's turn ended (the SAC-M8 Grok run
    /// of 2026-12-10, `issues/2026-12-09-a-key-that-answers-an-agents-startup-dialog-holds-the-typed-launch-prompt.org`):
    /// empty, though the preamble's echo above it starts with the prompt
    /// glyph, so the dialog's `y` the composer model still counts holds
    /// nothing; and text in the box holds the gate.
    #[test]
    fn grok_s_boxed_composer_reads_empty_after_the_first_turn() {
        let grok = ah_agent_activity::declaration_for("grok").expect("grok");
        let wall = "─".repeat(60);
        let top = format!("  ╭{wall}╮");
        let bottom = format!("  ╰{wall}╯");
        let after_turn = |input: &str| {
            let input = format!("  │ {input:<59}│");
            [
                "     ❯ # Agent Harbor Environment System Instructions (Lite)",
                "     Ready.",
                "",
                "     Worked for 0.7s",
                top.as_str(),
                input.as_str(),
                bottom.as_str(),
                "  Shift+Tab:mode  │  Ctrl+x:shortcuts",
            ]
            .join("\n")
        };
        let empty = after_turn("❯");
        assert_eq!(
            composer_on_screen_text(grok, &screen(&[&empty], &[&empty])),
            ComposerOnScreen::Empty
        );
        let typed = after_turn("❯ y");
        assert_eq!(
            composer_on_screen_text(grok, &screen(&[&typed], &[&typed])),
            ComposerOnScreen::Text
        );
    }

    /// Cursor CLI 2026.11.10-731fb78's composer as the gate reads it, on the
    /// screens the SAC-M8 harness captured after its workspace-trust dialog
    /// was answered `a` and the preamble's turn ended (2026-12-10; the
    /// fixtures of `ah-agent-activity`): the placeholder `Add a follow-up` is
    /// an empty composer, so the dialog's `a` the composer model still counts
    /// holds nothing; a typed line holds the gate; the slash-command menu
    /// and the dialog itself cannot be read, so the model's count stands.
    /// The undimmed text is the plain text here: Cursor CLI's draft is read
    /// from the screen's text alone (`DraftSource::ScreenPlaceholder`).
    #[test]
    fn cursor_s_padded_composer_reads_empty_after_the_first_turn() {
        let cursor = ah_agent_activity::declaration_for_software("cursor-cli").expect("cursor");
        let read = |fixture: &str| composer_on_screen_text(cursor, &screen(&[fixture], &[fixture]));
        assert_eq!(
            read(include_str!(
                "../../ah-agent-activity/tests/fixtures/idle-prompts/cursor-after-turn.screen"
            )),
            ComposerOnScreen::Empty
        );
        assert_eq!(
            read(include_str!(
                "../../ah-agent-activity/tests/fixtures/drafts/cursor-draft1.screen"
            )),
            ComposerOnScreen::Text
        );
        assert_eq!(
            read(include_str!(
                "../../ah-agent-activity/tests/fixtures/idle-prompts/cursor-slash-menu.screen"
            )),
            ComposerOnScreen::Unknown
        );
        assert_eq!(
            read(include_str!(
                "../../ah-agent-activity/tests/fixtures/dialogs/cursor-trust.screen"
            )),
            ComposerOnScreen::Unknown
        );
    }
}

/// The session socket this recording binds: the one it was asked for, unless
/// another live recorder already serves that path, in which case a private
/// path of its own (whose owner is returned and must outlive the socket).
///
/// The command-trace shim's passthrough rewrite records an agent's command in
/// a nested `ah agent record --passthrough --session-socket <S>`, where `S` is
/// whatever `AH_CMDTRACE_SESSION_SOCKET` names — the **enclosing** recorder's
/// own session socket, which it exports to its children. Binding `S` replaced
/// the enclosing recorder's listener and removing it on exit took its
/// followers away for good (`issues/2026-10-17-an-agents-first-exec-under-a-session-socket-recording-clobbers-the-recorder.org`).
fn claim_session_socket(
    requested: Option<String>,
) -> Result<(
    Option<String>,
    Option<ah_core::task_manager_wire::ScopedSocketPath>,
)> {
    let Some(requested) = requested else {
        return Ok((None, None));
    };
    if !ah_recorder::passthrough_recorder::session_socket_is_served(Path::new(&requested)) {
        return Ok((Some(requested), None));
    }
    let scoped = allocate_scoped_recorder_socket("ses-", "session.sock")?;
    let own = scoped.path().to_string_lossy().into_owned();
    warn!(
        requested = %requested,
        own = %own,
        "the requested session socket is served by another live recorder (this recording is \
         nested in it); binding a session socket of its own instead"
    );
    Ok((Some(own), Some(scoped)))
}

fn decode_initial_input(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'\\' || i + 1 >= bytes.len() {
            out.push(bytes[i]);
            i += 1;
            continue;
        }

        match bytes[i + 1] {
            b'r' => {
                out.push(b'\r');
                i += 2;
            }
            b'n' => {
                out.push(b'\n');
                i += 2;
            }
            b't' => {
                out.push(b'\t');
                i += 2;
            }
            b'\\' => {
                out.push(b'\\');
                i += 2;
            }
            b'x' if i + 3 < bytes.len() => {
                let hi = (bytes[i + 2] as char).to_digit(16);
                let lo = (bytes[i + 3] as char).to_digit(16);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    out.push(((hi << 4) | lo) as u8);
                    i += 4;
                } else {
                    out.extend_from_slice(&bytes[i..=i + 1]);
                    i += 2;
                }
            }
            _ => {
                out.extend_from_slice(&bytes[i..=i + 1]);
                i += 2;
            }
        }
    }

    out
}

/// How long `--initial-input` waits for the recorded program to be ready for
/// typed input (see [`wait_until_ready_for_typed_input`]). A program that
/// reads lines (a shell's `read`) never is, and reads the input correctly as
/// the line it is, so after this the input is typed anyway.
const INITIAL_INPUT_READY_LIMIT: Duration = Duration::from_secs(10);

/// Wait, at most `limit`, until the recorded program's prompt takes typed
/// input as typed: it reads its terminal key by key, and it has turned
/// bracketed paste on (`paste_mode`, which the main loop publishes).
///
/// Typed while the terminal is still in line mode, the input is echoed by the
/// terminal and its submit key turned into a line feed, which a TUI's
/// composer takes as a newline, not as Enter. And an interactive TUI takes
/// its terminal out of line mode before its composer is up: Cursor's text
/// input turns bracketed paste on when it mounts, Claude Code's and Codex's
/// TUIs when they start, and keys read before that are handled by whatever
/// was listening, or not at all. Where the terminal mode cannot be told
/// (Windows), bracketed paste alone is waited for.
async fn wait_until_ready_for_typed_input(
    probe: &ah_recorder::PtyInputModeProbe,
    mut paste_mode: tokio::sync::watch::Receiver<bool>,
    limit: Duration,
) {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let reads_keys = probe.reads_by_line() != Some(true);
        let pastes = *paste_mode.borrow_and_update();
        if reads_keys && pastes {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            // Right for a program that reads lines; for an interactive agent
            // that is merely slow to start, the input may not be submitted.
            warn!(
                ?limit,
                reads_by_line = !reads_keys,
                bracketed_paste = pastes,
                "--initial-input: the program is still not ready for typed input; typing anyway"
            );
            return;
        }
        // Either fact can change first; the paste mode wakes this at once,
        // the terminal mode is polled. Once the main loop has stopped
        // publishing, `changed` fails at once, so then only sleep.
        if let Ok(Err(_)) =
            tokio::time::timeout(Duration::from_millis(50), paste_mode.changed()).await
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn split_initial_input_submit(mut bytes: Vec<u8>) -> (Vec<u8>, Option<u8>) {
    let submit = bytes.last().copied().filter(|byte| matches!(byte, b'\r' | b'\n'));
    if submit.is_some() {
        bytes.pop();
    }
    (bytes, submit)
}

/// Attempt to resize the terminal window using Crossterm
/// This uses the SetSize command which may not work on all terminals
/// Note: Not all terminals support programmatic resizing
fn try_resize_terminal(rows: u16, cols: u16) -> Result<()> {
    use crossterm::{execute, terminal::SetSize};
    use std::io::stdout;

    // Attempt to resize the terminal
    let _ = execute!(stdout(), SetSize(cols, rows));

    // Give the terminal a moment to process the resize request
    std::thread::sleep(std::time::Duration::from_millis(100));

    // Check if the resize actually worked
    match crossterm::terminal::size() {
        Ok((actual_cols, actual_rows)) => {
            if actual_cols == cols && actual_rows == rows {
                debug!("Terminal successfully resized to {}x{}", cols, rows);
            } else {
                warn!(
                    "Terminal resize requested ({}x{}) but current size is {}x{}. \
                     This may happen if the terminal doesn't support programmatic resizing \
                     or if resizing is disabled.",
                    cols, rows, actual_cols, actual_rows
                );
            }
        }
        Err(e) => {
            debug!("Could not verify terminal size after resize attempt: {}", e);
        }
    }

    Ok(())
}

/// Allocate a complete generated recorder socket path and its cleanup owner.
fn allocate_scoped_recorder_socket(
    directory_prefix: &str,
    socket_file_name: &str,
) -> Result<ah_core::task_manager_wire::ScopedSocketPath> {
    ah_core::task_manager_wire::ScopedSocketPath::new(directory_prefix, socket_file_name)
        .with_context(|| format!("Failed to create scoped path for {socket_file_name}"))
}

/// Set up the recorder IPC endpoint used for snapshot notifications.
///
/// Returns the scoped path owner, published endpoint path, server, and command
/// receiver. The owner must outlive the server because dropping it removes the
/// private endpoint directory.
async fn setup_recorder_ipc_socket(
    current_byte_offset: Arc<std::sync::atomic::AtomicU64>,
) -> Result<(
    ah_core::task_manager_wire::ScopedSocketPath,
    std::path::PathBuf,
    ah_recorder::ipc::IpcServer,
    mpsc::UnboundedReceiver<ah_recorder::ipc::IpcCommand>,
)> {
    use ah_recorder::ipc::{IpcServer, IpcServerConfig};
    use std::env;

    // Allocate the random directory and final path as one unit so the portable
    // Unix socket budget includes every pathname component.
    let scoped_socket_path = allocate_scoped_recorder_socket("rec-", "recorder.sock")
        .context("Failed to allocate recorder IPC endpoint")?;
    let socket_path = scoped_socket_path.path().to_path_buf();

    // A daemon an `ah` command in the agent's tree would start must not join
    // the tree, whose supervisor retires it with the session: this recorder,
    // outside the tree, starts its own daemon on such a command's behalf
    // (`ah_server::daemon_spawn_route`, specs/Live-Upgrades.md OD-6).
    let daemon_spawner = ah_recorder::ipc::DaemonSpawner(std::sync::Arc::new(|| {
        ah_server::client::spawn_daemon_for_session_tree(&recording_daemon_ensure_options())
            .map_err(|error| format!("{error:#}"))
    }));
    let ipc_config = IpcServerConfig {
        socket_path: socket_path.clone(),
        daemon_spawner: Some(daemon_spawner),
    };

    // Set environment variable so external commands know how to connect
    env::set_var(
        "AH_RECORDER_IPC_SOCKET",
        socket_path.to_string_lossy().to_string(),
    );
    ah_server::daemon_spawn_route::advertise_recorder(
        &socket_path,
        &daemon_pid_file_path_for_recording(),
    );

    // Start IPC server
    let (ipc_server, ipc_rx) = IpcServer::start(ipc_config, current_byte_offset)
        .await
        .context("Failed to start IPC server")?;

    Ok((scoped_socket_path, socket_path, ipc_server, ipc_rx))
}

/// Request from the command trace bridge forwarding task to trigger a snapshot
/// in the main event loop when a traced command completes.
struct CmdTraceSnapshotRequest {
    /// Stable key for logging/correlation of a shim-triggered snapshot.
    execution_id: String,
    /// Tool name from the expected-event stream, when this snapshot came from
    /// a protocol ToolResult rather than a raw process/file trace.
    tool_name: Option<String>,
    /// Tool call ID from the expected-event stream, when this snapshot came
    /// from a protocol ToolResult rather than a raw process/file trace.
    tool_use_id: Option<String>,
    /// Index into the ExpectedEventTimeline for snapshots with an LLM tool ID.
    expected_event_index: Option<u32>,
}

fn push_pending_cmdtrace_snapshot(
    queue: &SharedPendingCmdTraceSnapshots,
    req: CmdTraceSnapshotRequest,
) {
    if let Ok(mut queue) = queue.lock() {
        queue.push_back(req);
    }
}

fn pop_pending_cmdtrace_snapshot(
    queue: &SharedPendingCmdTraceSnapshots,
) -> Option<CmdTraceSnapshotRequest> {
    queue.lock().ok()?.pop_front()
}

/// Peek the tool name of the request at the front of the pending queue without
/// consuming it. Used by the Gemini TUI tool-boundary path to match a rendered
/// `✓ <Tool>` block against the next deferred ToolResult snapshot before popping.
fn peek_pending_cmdtrace_snapshot_tool_name(
    queue: &SharedPendingCmdTraceSnapshots,
) -> Option<String> {
    queue.lock().ok()?.front()?.tool_name.clone()
}

fn process_cmdtrace_snapshot_request(
    session: &mut RecordingSession,
    hooks_active: &AtomicBool,
    shim_snapshot_id_counter: &mut u64,
    agent_event_idx: &mut u32,
    req: CmdTraceSnapshotRequest,
) -> bool {
    // Suppress shim snapshots when hooks are active. Native hooks are more
    // precise and already write their own AHR snapshot events.
    if hooks_active.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }

    let snapshot_id = *shim_snapshot_id_counter;
    *shim_snapshot_id_counter += 1;
    let ts_ns = ah_recorder::now_ns();
    let label = format!("shim-{}", req.execution_id);

    info!(
        snapshot_id,
        execution_id = %req.execution_id,
        "Shim-triggered snapshot on CommandEnd"
    );

    if let Err(e) = session.process_snapshot_event_with_event_indices(
        snapshot_id,
        Some(&label),
        ts_ns,
        req.tool_use_id.as_deref(),
        req.expected_event_index,
        0, // observed_event_idx: not resolved by fusion buffer
    ) {
        error!(error = %e, "Failed to process shim-triggered snapshot");
        return false;
    }

    if let (Some(tool_name), Some(tool_use_id)) = (&req.tool_name, &req.tool_use_id) {
        let event = SessionEvent::tool_result(
            tool_name.clone(),
            "protocol tool result accepted for snapshot".to_string(),
            tool_use_id.clone(),
            SessionToolStatus::Completed,
            ts_ns,
        );
        if let Err(e) =
            write_session_event_record(session, &event, *agent_event_idx, EVENT_TAG_TOOL_EXECUTION)
        {
            error!(error = %e, "Failed to write protocol ToolResult event");
            return false;
        }
        *agent_event_idx = agent_event_idx.saturating_add(1);
    }

    true
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ExpectedToolSnapshot {
    tool_name: String,
    tool_use_id: String,
    event_index: u32,
}

type SharedExpectedToolSnapshots = Arc<Mutex<VecDeque<ExpectedToolSnapshot>>>;
type SharedSnapshottedToolResultIds = Arc<Mutex<HashSet<String>>>;
type SharedPendingCmdTraceSnapshots = Arc<Mutex<VecDeque<CmdTraceSnapshotRequest>>>;

fn push_expected_tool_snapshot(
    queue: &SharedExpectedToolSnapshots,
    tool_name: &str,
    tool_use_id: &str,
    event_index: u32,
) {
    if let Ok(mut queue) = queue.lock() {
        queue.push_back(ExpectedToolSnapshot {
            tool_name: tool_name.to_string(),
            tool_use_id: tool_use_id.to_string(),
            event_index,
        });
    }
}

fn pop_expected_tool_snapshot(queue: &SharedExpectedToolSnapshots) -> Option<ExpectedToolSnapshot> {
    queue.lock().ok()?.pop_front()
}

fn copilot_file_action_from_marker_line(marker_line: &str) -> Option<&str> {
    let trimmed = marker_line.trim_start();
    let rest = trimmed.strip_prefix("└ ").or_else(|| trimmed.strip_prefix("● "))?;
    let (action, _tail) = rest.split_once(' ')?;
    matches!(action, "Create" | "Edit" | "Delete").then_some(action)
}

fn expected_tool_snapshot_matches_copilot_file_action(
    expected: &ExpectedToolSnapshot,
    action: &str,
) -> bool {
    let tool_name = expected.tool_name.to_ascii_lowercase();
    let tool_use_id = expected.tool_use_id.to_ascii_lowercase();
    let expected_text = format!("{tool_name} {tool_use_id}");

    match action {
        "Create" => {
            expected_text.contains("write")
                || expected_text.contains("create")
                || expected_text.contains("add")
        }
        "Edit" => {
            expected_text.contains("edit")
                || expected_text.contains("update")
                || expected_text.contains("modify")
        }
        "Delete" => expected_text.contains("delete") || expected_text.contains("remove"),
        _ => false,
    }
}

fn expected_tool_snapshot_has_copilot_file_action(expected: &ExpectedToolSnapshot) -> bool {
    ["Create", "Edit", "Delete"]
        .into_iter()
        .any(|action| expected_tool_snapshot_matches_copilot_file_action(expected, action))
}

fn expected_tool_snapshot_matches_goose_header(
    expected: &ExpectedToolSnapshot,
    marker_line: &str,
) -> bool {
    let Some(rendered_tool_name) = TerminalState::goose_text_tool_header_tool_name(marker_line)
    else {
        return false;
    };
    // The `developer__` extension qualifier is not part of the tool's identity:
    // the header row never carries it, and goose 1.50.1 declares the tools
    // themselves bare on the wire, so the announced expected name may arrive
    // either way depending on whether it was reconciled against the live
    // catalog. Compare the tool, not the qualifier.
    let expected_tool_name = expected
        .tool_name
        .strip_prefix("developer__")
        .unwrap_or(expected.tool_name.as_str());
    expected_tool_name == rendered_tool_name
}

fn should_defer_tool_result_to_copilot_terminal_marker(tool_name: &str, tool_use_id: &str) -> bool {
    let expected = ExpectedToolSnapshot {
        tool_name: tool_name.to_string(),
        tool_use_id: tool_use_id.to_string(),
        event_index: 0,
    };
    expected_tool_snapshot_has_copilot_file_action(&expected)
}

fn terminal_marker_matches_expected_tool_snapshot(
    marker_kind: TerminalToolMarkerKind,
    marker_line: &str,
    expected: &ExpectedToolSnapshot,
) -> bool {
    match marker_kind {
        TerminalToolMarkerKind::CopilotNativeFileTool => {
            copilot_file_action_from_marker_line(marker_line).is_some_and(|action| {
                expected_tool_snapshot_matches_copilot_file_action(expected, action)
            })
        }
        TerminalToolMarkerKind::GooseDeveloperToolBlock => {
            expected_tool_snapshot_matches_goose_header(expected, marker_line)
        }
    }
}

fn terminal_marker_expected_mismatch_reason(
    queue: &SharedExpectedToolSnapshots,
    marker_kind: TerminalToolMarkerKind,
    marker_line: &str,
) -> Option<String> {
    let queue = queue.lock().ok()?;
    let expected = queue.front()?;
    (!terminal_marker_matches_expected_tool_snapshot(marker_kind, marker_line, expected)).then(
        || {
            format!(
                "mismatched_expected tool={} id={}",
                expected.tool_name, expected.tool_use_id
            )
        },
    )
}

fn remove_expected_tool_snapshot(
    queue: &SharedExpectedToolSnapshots,
    tool_use_id: &str,
) -> Option<ExpectedToolSnapshot> {
    let mut queue = queue.lock().ok()?;
    let index = queue.iter().position(|expected| expected.tool_use_id == tool_use_id)?;
    queue.remove(index)
}

fn mark_snapshotted_tool_result_id(
    snapshotted_ids: &SharedSnapshottedToolResultIds,
    tool_use_id: &str,
) {
    if let Ok(mut snapshotted_ids) = snapshotted_ids.lock() {
        snapshotted_ids.insert(tool_use_id.to_string());
    }
}

fn has_snapshotted_tool_result_id(
    snapshotted_ids: &SharedSnapshottedToolResultIds,
    tool_use_id: &str,
) -> bool {
    snapshotted_ids.lock().is_ok_and(|ids| ids.contains(tool_use_id))
}

fn tool_result_snapshot_execution_id(tool_name: &str, tool_use_id: &str) -> String {
    format!("tool-result-{tool_name}:{tool_use_id}")
}

async fn wait_for_pending_expected_event(pending_expected_events: &AtomicUsize) -> bool {
    for _ in 0..20 {
        if pending_expected_events.load(Ordering::SeqCst) > 0 {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

fn try_consume_pending_expected_event(pending_expected_events: &AtomicUsize) -> Option<usize> {
    let mut pending = pending_expected_events.load(Ordering::SeqCst);
    while pending > 0 {
        match pending_expected_events.compare_exchange(
            pending,
            pending - 1,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => return Some(pending - 1),
            Err(observed) => pending = observed,
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalToolMarkerKind {
    CopilotNativeFileTool,
    GooseDeveloperToolBlock,
}

impl TerminalToolMarkerKind {
    fn trace_name(self) -> &'static str {
        match self {
            Self::CopilotNativeFileTool => "COPILOT_NATIVE_FILE_TOOL",
            Self::GooseDeveloperToolBlock => "GOOSE_DEVELOPER_TOOL_BLOCK",
        }
    }

    fn snapshot_label_prefix(self) -> &'static str {
        match self {
            Self::CopilotNativeFileTool => "copilot-terminal-marker",
            Self::GooseDeveloperToolBlock => "goose-terminal-marker",
        }
    }
}

#[derive(Debug)]
struct TerminalToolMarker {
    kind: TerminalToolMarkerKind,
    end: usize,
    line: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GooseRenderedToolBlock {
    ordinal: usize,
    header_line: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CodexRenderedToolBlock {
    ordinal: usize,
    marker_line: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GeminiRenderedToolBlock {
    ordinal: usize,
    marker_line: String,
}

#[derive(Debug, Default)]
struct CopilotNativeFileToolMarkerDetector {
    visible_line: Vec<u8>,
    pending_cr_line: Option<Vec<u8>>,
}

impl CopilotNativeFileToolMarkerDetector {
    fn observe(&mut self, data: &[u8]) -> Vec<TerminalToolMarker> {
        let mut markers = Vec::new();
        let mut idx = 0usize;

        if let Some(line) = self.pending_cr_line.take() {
            if data.first() == Some(&b'\n') {
                Self::maybe_push_marker(&mut markers, 1, line);
                idx = 1;
            } else {
                Self::maybe_push_marker(&mut markers, 0, line);
            }
        }

        while idx < data.len() {
            match data[idx] {
                0x1b => {
                    idx = skip_ansi_escape_sequence(data, idx);
                }
                b'\r' => {
                    let line = std::mem::take(&mut self.visible_line);
                    if idx + 1 >= data.len() {
                        self.pending_cr_line = Some(line);
                        idx += 1;
                    } else if data[idx + 1] == b'\n' {
                        idx += 2;
                        Self::maybe_push_marker(&mut markers, idx, line);
                    } else {
                        idx += 1;
                        Self::maybe_push_marker(&mut markers, idx, line);
                    }
                }
                b'\n' => {
                    let line = std::mem::take(&mut self.visible_line);
                    idx += 1;
                    Self::maybe_push_marker(&mut markers, idx, line);
                }
                byte => {
                    self.visible_line.push(byte);
                    idx += 1;
                }
            }
        }

        markers
    }

    fn maybe_push_marker(markers: &mut Vec<TerminalToolMarker>, end: usize, line: Vec<u8>) {
        let visible_line = String::from_utf8_lossy(&line).to_string();
        if TerminalState::is_copilot_native_file_tool_marker(&visible_line) {
            markers.push(TerminalToolMarker {
                kind: TerminalToolMarkerKind::CopilotNativeFileTool,
                end,
                line: visible_line.trim().to_string(),
            });
        }
    }
}

#[derive(Debug, Default)]
struct GooseRenderedToolBlockDetector {
    emitted_completed_blocks: usize,
}

#[derive(Debug, Default)]
struct CodexRenderedToolBlockDetector {
    emitted_completed_blocks: usize,
}

#[derive(Debug, Default)]
struct GeminiRenderedToolBlockDetector {
    emitted_completed_blocks: usize,
}

impl GooseRenderedToolBlockDetector {
    fn observe(&mut self, state: &TerminalState) -> Vec<GooseRenderedToolBlock> {
        let completed_blocks = completed_goose_rendered_tool_blocks(state);
        let new_blocks = completed_blocks
            .into_iter()
            .skip(self.emitted_completed_blocks)
            .collect::<Vec<_>>();
        self.emitted_completed_blocks += new_blocks.len();
        new_blocks
    }
}

impl CodexRenderedToolBlockDetector {
    fn observe(&self, state: &TerminalState) -> Vec<CodexRenderedToolBlock> {
        let completed_blocks = completed_codex_rendered_tool_blocks(state);
        completed_blocks
            .into_iter()
            .skip(self.emitted_completed_blocks)
            .collect::<Vec<_>>()
    }

    fn mark_emitted(&mut self, count: usize) {
        self.emitted_completed_blocks = self.emitted_completed_blocks.saturating_add(count);
    }
}

impl GeminiRenderedToolBlockDetector {
    fn observe(&self, state: &TerminalState) -> Vec<GeminiRenderedToolBlock> {
        let completed_blocks = completed_gemini_rendered_tool_blocks(state);
        completed_blocks
            .into_iter()
            .skip(self.emitted_completed_blocks)
            .collect::<Vec<_>>()
    }

    fn mark_emitted(&mut self, count: usize) {
        self.emitted_completed_blocks = self.emitted_completed_blocks.saturating_add(count);
    }
}

fn completed_codex_rendered_tool_blocks(state: &TerminalState) -> Vec<CodexRenderedToolBlock> {
    let mut completed_blocks = Vec::new();
    let mut ordinal = 0usize;
    let total = state.total_output_lines();

    for idx in 0..total {
        let Some(content) = state.line_content_by_line_index(LineIndex(idx)) else {
            continue;
        };
        if !TerminalState::is_completed_codex_tui_tool_marker(&content) {
            continue;
        }

        ordinal += 1;
        let has_following_segment_boundary = ((idx + 1)..total).any(|following_idx| {
            state
                .line_content_by_line_index(LineIndex(following_idx))
                .is_some_and(|line| line.trim_start().starts_with("• "))
        });
        if has_following_segment_boundary {
            completed_blocks.push(CodexRenderedToolBlock {
                ordinal,
                marker_line: content.trim_end().to_string(),
            });
        }
    }

    completed_blocks
}

/// Detect Gemini/Qwen TUI completed tool rows (`✓ WriteFile … → Accepted`,
/// `✓ Shell …`) that have rendered their full block, so the deferred protocol
/// ToolResult snapshot is captured when the durable marker is on screen rather
/// than after a fixed wall-clock delay. Mirroring the Codex TUI detector, a
/// completed row is only reported once a stable following boundary has rendered
/// below it: the box bottom-border that closes the tool block, or the marker of
/// the next completed tool operation. (A bare blank line is not a boundary —
/// `total_output_lines()` always includes the terminal's trailing blank grid
/// rows below the cursor.) Requiring this boundary keeps the snapshot's raw
/// cursor within re-anchoring range of the `✓ <Tool>` marker instead of
/// drifting far below it once the long transcript scrolls.
fn completed_gemini_rendered_tool_blocks(state: &TerminalState) -> Vec<GeminiRenderedToolBlock> {
    let mut completed_blocks = Vec::new();
    let mut ordinal = 0usize;
    let total = state.total_output_lines();

    for idx in 0..total {
        let Some(content) = state.line_content_by_line_index(LineIndex(idx)) else {
            continue;
        };
        if !TerminalState::is_completed_gemini_tui_tool_marker(&content) {
            continue;
        }

        ordinal += 1;
        let has_following_block_terminator = ((idx + 1)..total).any(|following_idx| {
            state.line_content_by_line_index(LineIndex(following_idx)).is_some_and(|line| {
                TerminalState::is_tui_tool_block_bottom_border(&line)
                    || TerminalState::is_completed_gemini_tui_tool_marker(&line)
            })
        });
        if has_following_block_terminator {
            completed_blocks.push(GeminiRenderedToolBlock {
                ordinal,
                marker_line: content.trim_end().to_string(),
            });
        }
    }

    completed_blocks
}

fn completed_goose_rendered_tool_blocks(state: &TerminalState) -> Vec<GooseRenderedToolBlock> {
    let mut completed_blocks = Vec::new();
    let mut active_header: Option<GooseRenderedToolBlock> = None;
    let mut active_has_detail = false;
    let mut header_ordinal = 0usize;

    for idx in 0..state.total_output_lines() {
        let Some(content) = state.line_content_by_line_index(LineIndex(idx)) else {
            continue;
        };
        let trimmed = content.trim();
        let is_header = TerminalState::is_goose_text_tool_header_marker(&content);

        if is_header {
            if let Some(header) = active_header.take() {
                if active_has_detail {
                    completed_blocks.push(header);
                }
            }

            header_ordinal += 1;
            active_header = Some(GooseRenderedToolBlock {
                ordinal: header_ordinal,
                header_line: content.trim_end().to_string(),
            });
            active_has_detail = false;
            continue;
        }

        if active_header.is_none() {
            continue;
        }

        if trimmed.is_empty() {
            if active_has_detail {
                if let Some(header) = active_header.take() {
                    completed_blocks.push(header);
                }
                active_has_detail = false;
            }
            continue;
        }

        if !TerminalState::is_tool_marker(&content) {
            active_has_detail = true;
        }
    }

    completed_blocks
}

fn skip_ansi_escape_sequence(data: &[u8], start: usize) -> usize {
    if data.get(start + 1) == Some(&b'[') {
        let mut idx = start + 2;
        while idx < data.len() {
            if (0x40..=0x7e).contains(&data[idx]) {
                return idx + 1;
            }
            idx += 1;
        }
        return data.len();
    }

    if data.get(start + 1) == Some(&b']') {
        let mut idx = start + 2;
        while idx < data.len() {
            if data[idx] == 0x07 {
                return idx + 1;
            }
            if data[idx] == 0x1b && data.get(idx + 1) == Some(&b'\\') {
                return idx + 2;
            }
            idx += 1;
        }
        return data.len();
    }

    (start + 1).min(data.len())
}

/// Locate the `libah_command_trace_shim` shared library for LD_PRELOAD injection.
///
/// Search order:
/// 1. `AH_CMDTRACE_SHIM_PATH` env var (explicit override)
/// 2. The shim already loaded into this process
///    ([`ah_command_trace_proto::shim_artifact::loaded_in_process`]): a
///    recorder started under a session's shim gives the recorded command that
///    same file, which it would inherit by propagation anyway, so the command
///    loads one copy (`specs/Command-Execution-Tracing.md`, "Several copies of
///    the shim")
/// 3. Next to the current executable
/// 4. Current executable's deps/lib siblings
/// 5. Workspace Cargo target directory (dev builds)
fn find_command_trace_shim_lib() -> Option<PathBuf> {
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
            search_dirs.push(dir.join("deps"));
            search_dirs.push(dir.join("lib"));
            if let Some(parent) = dir.parent() {
                search_dirs.push(parent.to_path_buf());
                search_dirs.push(parent.join("lib"));
                search_dirs.push(parent.join("deps"));
            }
        }
    }

    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
        if let Some(target_dir) = env::var_os("CARGO_TARGET_DIR") {
            let target_dir = PathBuf::from(target_dir);
            let target_dir = if target_dir.is_absolute() {
                target_dir
            } else {
                Path::new(manifest_dir).join("..").join("..").join(target_dir)
            };
            search_dirs.push(target_dir.join(&profile).join("deps"));
        }

        search_dirs.push(
            Path::new(manifest_dir)
                .join("..")
                .join("..")
                .join("target")
                .join(profile)
                .join("deps"),
        );
    }

    for dir in &search_dirs {
        if let Some(found) = scan_dir_for_shim_lib(dir) {
            return Some(found);
        }
    }

    None
}

/// Scan a single directory for a shim `.so` / `.dylib` artifact.
fn scan_dir_for_shim_lib(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        if name.starts_with("libah_command_trace_shim")
            && (name.ends_with(".so") || name.ends_with(".dylib"))
        {
            return Some(path);
        }
    }
    None
}

/// The `--auto-answer` set named in `AH_AUTO_ANSWER`, for a launcher that
/// builds [`RecordArgs`] as a struct literal rather than through clap.
///
/// This is the **env layer only**, not the resolved value: the CLI flag folds
/// into the merged configuration document rather than into the environment
/// (`ah_cli::config`'s `reconcile_auto_answer_key`), so a caller that has its
/// own flag must prefer it and fall back to this — which is what
/// `ah_cli::agent_launchers` does, in that order, so the precedence chain
/// (CLI > env) is preserved. An unparseable entry is dropped with a warning
/// rather than failing the launch: a misspelled category must not be able to
/// turn a recording into an error, and dropping it can only make Agent Harbor
/// answer *less*.
pub fn auto_answer_from_env() -> Option<Vec<ah_domain_types::AutoAnswerCategory>> {
    let raw = env::var("AH_AUTO_ANSWER").ok()?;
    let categories: Vec<ah_domain_types::AutoAnswerCategory> = raw
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| match entry.parse() {
            Ok(category) => Some(category),
            Err(e) => {
                warn!("ignoring an AH_AUTO_ANSWER entry: {e}");
                None
            }
        })
        .collect();
    Some(categories)
}

/// Merge a shim path into an existing preload env variable, avoiding duplicates.
/// The environment that loads the command-trace shim into a recorded
/// command's processes and points it at the bridge at `socket_path`:
/// `AH_CMDTRACE_SOCKET` and the veto's `AH_SAFETY_EXEC_VETO_SOCKET`, the shim's own logging off unless the operator set
/// it, the shim library prepended to `DYLD_INSERT_LIBRARIES` (macOS) or
/// `LD_PRELOAD`, and on macOS `AH_SANDBOX_TOOLS_DIR`, the drop-in
/// replacements for the protected system binaries
/// ([`ah_agents::sip_replacement_env`]). Without a built shim library the
/// socket is still exported and nothing is preloaded (logged).
///
/// The log switches are always passed explicitly, as this recorder's own
/// value or `0`, never left to inheritance: the PTY spawn
/// (`ah_recorder::pty`) withholds an inherited `AH_CMDTRACE_LOG` the
/// recording did not name, so a caller's `0` (every agent in an Agent Harbor
/// session has it) would reach the agent as unset.
fn command_trace_shim_env_vars(
    socket_path: &Path,
    session_copy_dir: Option<&Path>,
) -> Vec<(String, String)> {
    let socket = socket_path.to_string_lossy().into_owned();
    let mut env_vars = vec![
        ("AH_CMDTRACE_SOCKET".to_string(), socket.clone()),
        // The exec-time veto asks its own endpoint, never the trace socket,
        // so the hooks can pin it for every descendant while a nested recorder
        // still takes over tracing (specs/Command-Execution-Tracing.md § 8).
        // This bridge serves the session's exec policy, so it is both. It has
        // no effect unless the veto is switched on.
        (
            ah_command_trace_proto::exec_veto::EXEC_VETO_SOCKET_ENV.to_string(),
            socket,
        ),
    ];
    for key in ["AH_CMDTRACE_LOG", "STACKABLE_HOOKS_LOG"] {
        let value = env::var(key).unwrap_or_else(|_| "0".into());
        env_vars.push((key.into(), value));
    }

    // Inject the shim library (LD_PRELOAD / DYLD_INSERT_LIBRARIES) so the
    // shim is loaded into agent child processes. This is a no-op if the
    // shim binary is not found (e.g. not built).
    if let Some(shim_lib) = find_command_trace_shim_lib() {
        // A veto-armed session preloads its own copy, so no command it runs
        // can unhook its later children by removing the build tree the shim
        // was found in (`cargo clean`, `rm -rf target`): a child whose
        // preload names a missing file loads nothing, and the shim refuses
        // the exec once its own file is gone (Command-Execution-Tracing.md
        // § 8). A copy that cannot be made falls back to the original.
        let shim_lib = session_copy_dir
            .and_then(|dir| session_copy_of_shim(&shim_lib, dir))
            .unwrap_or(shim_lib);
        let preload_var = if cfg!(target_os = "macos") {
            "DYLD_INSERT_LIBRARIES"
        } else {
            "LD_PRELOAD"
        };
        let merged = prepend_preload_path(preload_var, &shim_lib);
        env_vars.push((preload_var.into(), merged));
        debug!(
            shim = %shim_lib.display(),
            preload_var,
            "Injecting command trace shim for child processes"
        );
    } else {
        debug!("Command trace shim library not found; shim injection skipped");
    }
    // On macOS the drop-in replacements for the protected system binaries,
    // which the shim's hooks execute in place of `/bin/sh`, `/bin/bash`, …
    // so what those run keeps the shim (Command-Execution-Tracing.md § 7).
    env_vars.extend(ah_agents::sip_replacement_env());
    env_vars
}

/// Make `path` read-only for everyone (r-x on Unix).
fn read_only(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o555))
    }
    #[cfg(not(unix))]
    {
        let mut permissions = std::fs::metadata(path)?.permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(path, permissions)
    }
}

/// Copy the shim into `dir` (the session's state directory), read-only, and
/// return the copy's path; `None` (logged) when it cannot be made.
fn session_copy_of_shim(shim: &Path, dir: &Path) -> Option<PathBuf> {
    let name = shim.file_name()?;
    let copy = dir.join(name);
    // Written beside the destination and renamed over it: a read-only copy
    // from an earlier run of a reused state directory cannot be opened for
    // writing, and a process that still maps the old file keeps its inode.
    let mut staging_name = std::ffi::OsString::from(".");
    staging_name.push(name);
    staging_name.push(format!(".{}", std::process::id()));
    let staging = dir.join(staging_name);
    let made = std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::copy(shim, &staging))
        .and_then(|_| read_only(&staging))
        .and_then(|()| std::fs::rename(&staging, &copy));
    if made.is_err() {
        let _ = std::fs::remove_file(&staging);
    }
    match made {
        Ok(()) => Some(copy),
        Err(error) => {
            warn!(shim = %shim.display(), dir = %dir.display(), %error, "could not make the session's copy of the command-trace shim; preloading the original");
            None
        }
    }
}

#[cfg(all(test, unix))]
mod session_copy_of_shim_tests {
    use super::session_copy_of_shim;
    use std::os::unix::fs::PermissionsExt as _;

    /// The session's copy is made read-only inside the session's directory,
    /// and a reused directory — whose earlier copy cannot be opened for
    /// writing — still gets a fresh one, so a second session neither fails
    /// nor silently preloads the original from the build tree.
    #[test]
    fn the_session_copy_is_read_only_and_a_reused_directory_is_refreshed() {
        let tmp = tempfile::tempdir().expect("a temp dir");
        let shim = tmp.path().join("libshim.so");
        std::fs::write(&shim, b"first").expect("a stand-in shim");
        let state = tmp.path().join("state");

        let copy = session_copy_of_shim(&shim, &state).expect("the first copy");
        assert_eq!(copy, state.join("libshim.so"));
        assert_eq!(std::fs::read(&copy).unwrap(), b"first");
        let mode = std::fs::metadata(&copy).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o555, "the copy must not be writable");

        std::fs::write(&shim, b"second").expect("a rebuilt shim");
        let again = session_copy_of_shim(&shim, &state).expect("a copy over a read-only one");
        assert_eq!(std::fs::read(&again).unwrap(), b"second");
        let leftovers: Vec<_> = std::fs::read_dir(&state)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with('.'))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no staging file may be left: {leftovers:?}"
        );
    }
}

fn prepend_preload_path(var: &str, shim_path: &Path) -> String {
    let shim = shim_path.to_string_lossy();
    let existing = std::env::var(var).unwrap_or_default();
    if existing.split(':').any(|entry| entry == shim.as_ref()) {
        return existing;
    }
    if existing.is_empty() {
        shim.into_owned()
    } else {
        format!("{shim}:{existing}")
    }
}

#[cfg(test)]
mod command_trace_shim_env_tests {
    use super::command_trace_shim_env_vars;
    use std::path::Path;

    /// Sets (`Some`) or removes (`None`) an environment variable for the
    /// duration of a test and restores what was there before.
    struct EnvGuard {
        key: &'static str,
        old_value: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn new(key: &'static str, value: Option<&str>) -> Self {
            let old_value = std::env::var_os(key);
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
            Self { key, old_value }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match self.old_value.as_ref() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn passed(env_vars: &[(String, String)], key: &str) -> Option<String> {
        env_vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    /// The shim log switches reach the recorded agent as explicit entries:
    /// the PTY spawn (`ah_recorder::pty`) withholds an inherited
    /// `AH_CMDTRACE_LOG` the recording did not name, which would leave the
    /// agent to the shim's default instead of the caller's choice (and that
    /// default was once "log"). A caller inside an Agent Harbor session
    /// has `AH_CMDTRACE_LOG=0`, and its sub-agent's one-shot answer — the
    /// caller's result — must not fill with the shim's log; an operator who
    /// asked for the log with `1` gets it.
    #[test]
    #[serial_test::serial(env)]
    fn the_shim_log_switches_reach_the_agent_as_the_caller_set_them() {
        let socket = Path::new("/nonexistent/cmdtrace.sock");
        for key in ["AH_CMDTRACE_LOG", "STACKABLE_HOOKS_LOG"] {
            for (caller, agent) in [(None, "0"), (Some("0"), "0"), (Some("1"), "1")] {
                let _guard = EnvGuard::new(key, caller);
                assert_eq!(
                    passed(&command_trace_shim_env_vars(socket, None), key).as_deref(),
                    Some(agent),
                    "{key} set to {caller:?} by the caller"
                );
            }
        }
    }
}

/// Session socket for follower terminals: the viewers of this recording.
/// Broadcasts PTY data, resizes and the exit, and accepts injected input.
///
/// The retained frames, the terminal model a late viewer is painted from and
/// the atomic publish/subscribe hand-off are `ah_recorder`'s, shared with the
/// passthrough recorder's session socket, so both serve followers the same way
/// (`specs/Live-Upgrades.md` § The runner's duties, duty 3).
#[derive(Clone)]
struct SessionSocket {
    backlog: Arc<Mutex<ah_recorder::passthrough_recorder::SessionBacklog>>,
    tx: broadcast::Sender<Vec<u8>>,
}

const SESSION_SOCKET_MAX_FRAMES: usize = 1_024;
const SESSION_SOCKET_MAX_BYTES: usize = 4 * 1024 * 1024; // 4 MiB

impl SessionSocket {
    /// A socket with no followers yet, whose terminal model starts at the
    /// agent's `cols` x `rows`.
    fn new(cols: u16, rows: u16) -> Self {
        let backlog = ah_recorder::passthrough_recorder::SessionBacklog::with_screen(
            SESSION_SOCKET_MAX_FRAMES,
            SESSION_SOCKET_MAX_BYTES,
            cols,
            rows,
        );
        let (tx, _) = broadcast::channel::<Vec<u8>>(1024);
        Self {
            backlog: Arc::new(Mutex::new(backlog)),
            tx,
        }
    }

    /// Subscribe at the exact backlog/live boundary, painted from the
    /// retained frames (the floor first). Every frame is then either in the
    /// first part or delivered by the subscription, never both.
    fn subscribe_with_backlog(&self) -> ah_recorder::passthrough_recorder::FollowerStart {
        ah_recorder::passthrough_recorder::subscribe_retained(&self.backlog, &self.tx)
            .unwrap_or_else(|| (Vec::new(), self.tx.subscribe()))
    }

    /// Subscribe a viewer that asked for the screen: the terminal model's
    /// snapshot, then the live frames from where it stops.
    fn subscribe_with_screen(&self) -> Option<ah_recorder::passthrough_recorder::FollowerStart> {
        ah_recorder::passthrough_recorder::subscribe_screen(&self.backlog, &self.tx)
    }

    /// Add a frame to the terminal model and replay history, and publish it,
    /// as one atomic hand-off.
    fn broadcast(&self, msg: &TaskManagerMessage) {
        ah_recorder::passthrough_recorder::publish_follower_frame(&self.backlog, &self.tx, msg);
    }
}

/// Why a session-socket steering frame was not applied when the recorder's
/// own loop has stopped taking them (the session is ending).
const SESSION_LOOP_GONE: &str = "the recording session is no longer taking input";

/// How long a session follower that is not painted from the screen may take
/// to accept one frame before it is dropped.
const SESSION_FOLLOWER_SEND_TIMEOUT: Duration = Duration::from_millis(500);

/// Write one already-framed message to a session follower and flush it.
/// `false` when the follower is gone, or did not accept it within
/// `send_timeout` when one is given: a slow follower is dropped rather than
/// stalling the others.
async fn write_session_follower_frame<W>(
    writer: &mut W,
    frame: &[u8],
    send_timeout: Option<Duration>,
) -> bool
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let written = match send_timeout {
        Some(limit) => match timeout(limit, writer.write_all(frame)).await {
            Ok(result) => result,
            Err(_) => {
                debug!("Follower timed out during a write");
                return false;
            }
        },
        None => writer.write_all(frame).await,
    };
    if let Err(error) = written {
        debug!(%error, "Follower write failed");
        return false;
    }
    if let Err(error) = writer.flush().await {
        warn!(%error, "Follower flush failed");
        return false;
    }
    true
}

fn retryable_session_socket_accept_error(error: &std::io::Error) -> bool {
    if matches!(
        error.kind(),
        std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::ConnectionAborted
    ) {
        return true;
    }

    #[cfg(unix)]
    {
        matches!(error.raw_os_error(), Some(libc::EMFILE | libc::ENFILE))
    }
    #[cfg(not(unix))]
    {
        false
    }
}

async fn setup_session_socket(
    path: &PathBuf,
    inject_tx: mpsc::UnboundedSender<InjectedInput>,
    signal_tx: mpsc::UnboundedSender<u32>,
    resize_tx: mpsc::UnboundedSender<(u16, u16)>,
    answer_tx: mpsc::UnboundedSender<QuestionAnswer>,
    (cols, rows): (u16, u16),
) -> Result<(SessionSocket, SessionSocketServer)> {
    // Never take over a socket another live recorder serves (see
    // `claim_session_socket`); a socket file nobody serves is a leftover.
    if ah_recorder::passthrough_recorder::session_socket_is_served(path) {
        anyhow::bail!(
            "the session socket {} is served by another live recorder; refusing to take it over",
            path.display()
        );
    }
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Owner-only from the moment it is reachable: its directory may be shared
    // (`/tmp/ah-sess` without a runtime directory), and a peer that connects
    // may steer the session.
    let mut listener = IpcListener::bind_owner_only(path)
        .with_context(|| format!("Failed to bind session socket at {}", path.display()))?;

    let session_socket = SessionSocket::new(cols, rows);
    let session_socket_main = session_socket.clone();
    let path_clone = path.clone();
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel();

    let handle = tokio::spawn(async move {
        let mut clients = tokio::task::JoinSet::new();
        loop {
            let accepted = tokio::select! {
                _ = &mut shutdown_rx => break,
                completed = clients.join_next(), if !clients.is_empty() => {
                    if let Some(Err(error)) = completed {
                        if !error.is_cancelled() {
                            warn!(%error, "Session follower task failed");
                        }
                    }
                    continue;
                }
                accepted = listener.accept_with_peer() => accepted,
            };
            match accepted {
                Ok((stream, peer)) => {
                    // Only a process the kernel attests runs outside every
                    // sandbox may follow the output or steer the session; any
                    // other connection is closed here, before a frame.
                    if let Err(refusal) = ah_core::recorder_control::authorize_following(&peer) {
                        debug!(%refusal, "Closed a session socket connection that may not follow");
                        drop(stream);
                        continue;
                    }
                    let steering = ah_core::recorder_control::authorize_steering(&peer);
                    let session_socket = session_socket_main.clone();
                    let inject_tx = inject_tx.clone();
                    let signal_tx = signal_tx.clone();
                    let resize_tx = resize_tx.clone();
                    let answer_tx = answer_tx.clone();
                    clients.spawn(async move {
                        let (mut reader, mut writer) = tokio::io::split(stream);

                        // Snapshot and subscribe while holding the backlog lock:
                        // every frame is then either in the snapshot or delivered
                        // by the subscription, with no gap between the two.
                        let (frames, mut rx) = session_socket.subscribe_with_backlog();
                        // A viewer's `ScreenBacklogRequest` (read below) swaps the
                        // writer onto a fresh subscription taken with the screen
                        // snapshot, so a late viewer is painted from the terminal
                        // model rather than the retained frames
                        // (`specs/Live-Upgrades-M3-Snapshot-Attach-Design.md`).
                        let (swap_tx, mut swap_rx) =
                            mpsc::unbounded_channel::<ah_recorder::passthrough_recorder::FollowerStart>();
                        // Frames for this connection alone — the answers to
                        // its `SessionControlAckRequest`s — written between
                        // whole output frames, never broadcast or kept.
                        let (direct_tx, mut direct_rx) = mpsc::unbounded_channel::<Vec<u8>>();
                        let writer_backlog = session_socket.backlog.clone();
                        let writer_loop = async move {
                            // A viewer's screen request seen during the replay
                            // cuts the replay short: the snapshot repaints it.
                            let mut pending = None;
                            for frame in frames {
                                if let Ok(swap) = swap_rx.try_recv() {
                                    pending = Some(swap);
                                    break;
                                }
                                // A command-only client waits for its answer,
                                // not for the backlog: it goes out at once.
                                while let Ok(direct) = direct_rx.try_recv() {
                                    if !write_session_follower_frame(&mut writer, &direct, Some(SESSION_FOLLOWER_SEND_TIMEOUT)).await {
                                        return;
                                    }
                                }
                                if !write_session_follower_frame(&mut writer, &frame, Some(SESSION_FOLLOWER_SEND_TIMEOUT)).await {
                                    debug!("Follower gone during backlog replay");
                                    return;
                                }
                            }
                            // A follower that cannot take a write within the
                            // timeout is dropped, and so is one that falls
                            // behind the broadcast (Lagged), unless it is
                            // painted from the screen: it is never timed out (a
                            // timeout mid-frame would leave it waiting for the
                            // rest of a frame), and a lag repaints it from a
                            // fresh snapshot.
                            let mut screen = false;
                            loop {
                                let timeout = (!screen).then_some(SESSION_FOLLOWER_SEND_TIMEOUT);
                                // A queued snapshot is handled before the
                                // subscription it replaces, so a lag on the old
                                // one cannot pre-empt it.
                                let (snapshot, new_rx) = if let Some(swap) = pending.take() {
                                    swap
                                } else {
                                    tokio::select! {
                                        biased;
                                        Some(direct) = direct_rx.recv() => {
                                            if !write_session_follower_frame(&mut writer, &direct, timeout).await {
                                                break;
                                            }
                                            continue;
                                        }
                                        Some(swap) = swap_rx.recv() => swap,
                                        received = rx.recv() => match received {
                                            Ok(frame) => {
                                                if !write_session_follower_frame(&mut writer, &frame, timeout).await {
                                                    break;
                                                }
                                                continue;
                                            }
                                            Err(broadcast::error::RecvError::Lagged(_)) if screen => {
                                                debug!("Screen follower lagged; repainting it from the model");
                                                let Some(swap) =
                                                    ah_recorder::passthrough_recorder::resubscribe_screen(
                                                        &writer_backlog,
                                                        &rx,
                                                    )
                                                else {
                                                    warn!("Session backlog mutex poisoned; evicting lagged follower");
                                                    break;
                                                };
                                                swap
                                            }
                                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                                warn!("Follower lagged; evicting slow session follower");
                                                break;
                                            }
                                            Err(_) => break,
                                        },
                                    }
                                };
                                // The snapshot was taken with `new_rx`: the frames
                                // the old subscription still holds are already in
                                // it, so they are dropped with it.
                                rx = new_rx;
                                screen = true;
                                for frame in snapshot {
                                    if !write_session_follower_frame(&mut writer, &frame, None).await {
                                        return;
                                    }
                                }
                            }
                        };
                        tokio::pin!(writer_loop);

                        // Read control messages immediately, concurrently with
                        // backlog replay. Command-only clients do not consume PTY
                        // output; their InjectInput/Signal/Answer frames must not
                        // depend on the outbound socket buffer accepting backlog.
                        //
                        // The READER — never the writer — decides when this
                        // follower is finished. A command-only client writes one
                        // frame and closes immediately, which makes the very next
                        // backlog write fail (`os error 232`, "the pipe is being
                        // closed", on Windows named pipes; `EPIPE` on a unix
                        // socket). Tearing the task down on that would discard the
                        // frame ALREADY sitting in the receive buffer, and whether
                        // it did was a pure race against how much backlog had to be
                        // replayed first. Once the writer is done we simply stop
                        // polling it and keep draining the reader until it reports
                        // EOF, which is what actually proves the client is gone.
                        //
                        // A client that closes before this connection is even
                        // accepted is another matter: on macOS the kernel no
                        // longer reports its pid, so `steering` refuses it. A
                        // command-only client therefore asks for an
                        // acknowledgement (`SessionControlAckRequest`, answered
                        // below) and stays connected until it has it
                        // (`ah_core::session_control`).
                        let mut writer_done = false;
                        // Why a steering frame since the last acknowledgement
                        // request was not applied, if one was not.
                        let mut not_applied: Option<String> = None;
                        loop {
                            let message = tokio::select! {
                                () = &mut writer_loop, if !writer_done => {
                                    writer_done = true;
                                    continue;
                                }
                                message = TaskManagerMessage::read_from(&mut reader) => message,
                            };
                            if let (
                                Ok(
                                    TaskManagerMessage::InjectInput(_)
                                    | TaskManagerMessage::Signal(_)
                                    | TaskManagerMessage::PtyResize(_)
                                    | TaskManagerMessage::DeliverQuestionAnswer(_)
                                    | TaskManagerMessage::DeliverManagerQuestionAnswer(_),
                                ),
                                Err(refusal),
                            ) = (&message, &steering)
                            {
                                warn!(%refusal, "Ignoring a session-socket control frame from a sandboxed follower");
                                continue;
                            }
                            match message {
                                Ok(TaskManagerMessage::InjectInput(bytes)) => {
                                    // A follower's keystrokes, the WebUI
                                    // terminal, a sandboxed launch's stdin,
                                    // or Agent Harbor steering — one frame
                                    // type for all of them.
                                    if inject_tx.send((InjectedInputOrigin::Remote, bytes)).is_err() {
                                        not_applied.get_or_insert_with(|| SESSION_LOOP_GONE.to_string());
                                    }
                                }
                                Ok(TaskManagerMessage::Signal(signal)) => {
                                    if signal_tx.send(signal).is_err() {
                                        not_applied.get_or_insert_with(|| SESSION_LOOP_GONE.to_string());
                                    }
                                }
                                Ok(TaskManagerMessage::PtyResize((c, r))) => {
                                    if let Err(error) = validate_runtime_terminal_resize(c, r) {
                                        warn!(%error, cols = c, rows = r, "Ignoring invalid task-manager PTY resize");
                                        not_applied.get_or_insert_with(|| format!("invalid PTY resize {c}x{r}: {error}"));
                                        continue;
                                    }
                                    session_socket.broadcast(&TaskManagerMessage::PtyResize((c, r)));
                                    if resize_tx.send((c, r)).is_err() {
                                        not_applied.get_or_insert_with(|| SESSION_LOOP_GONE.to_string());
                                    }
                                }
                                Ok(TaskManagerMessage::ScreenBacklogRequest(_)) => {
                                    // Take the snapshot and the subscription under one
                                    // lock, so the live frames start where it stops.
                                    let Some(swap) = session_socket.subscribe_with_screen() else {
                                        warn!("Session backlog mutex poisoned; ignoring screen request");
                                        continue;
                                    };
                                    // A writer that has finished has no use for it.
                                    let _ = swap_tx.send(swap);
                                }
                                Ok(TaskManagerMessage::DeliverQuestionAnswer(bytes)) => {
                                    // M14 human path: route the human answer to the
                                    // record loop, which owns the native-TUI question
                                    // pipe and calls deliver_answer.
                                    if answer_tx.send((ah_rest_api_contract::SessionDeliverer::Human, bytes)).is_err() {
                                        not_applied.get_or_insert_with(|| SESSION_LOOP_GONE.to_string());
                                    }
                                }
                                Ok(TaskManagerMessage::DeliverManagerQuestionAnswer(bytes)) => {
                                    // The Manager's answer takes the same route, as
                                    // the Manager's.
                                    if answer_tx.send((ah_rest_api_contract::SessionDeliverer::Manager, bytes)).is_err() {
                                        not_applied.get_or_insert_with(|| SESSION_LOOP_GONE.to_string());
                                    }
                                }
                                Ok(TaskManagerMessage::SessionControlAckRequest(id)) => {
                                    // The frames before this one were handled
                                    // in order above, so the answer covers all
                                    // of them (`ah_core::session_control`).
                                    let answer = match (&steering, not_applied.take()) {
                                        (Err(refusal), _) => SessionControlAckPayload::new(
                                            id,
                                            SESSION_CONTROL_REFUSED,
                                            &refusal.to_string(),
                                        ),
                                        (Ok(()), Some(reason)) => SessionControlAckPayload::new(
                                            id,
                                            SESSION_CONTROL_NOT_APPLIED,
                                            &reason,
                                        ),
                                        (Ok(()), None) => {
                                            SessionControlAckPayload::new(id, SESSION_CONTROL_APPLIED, "")
                                        }
                                    };
                                    // A writer that has finished cannot answer;
                                    // the client's bounded wait reports that.
                                    let _ = direct_tx.send(
                                        TaskManagerMessage::SessionControlAck(answer).to_length_prefixed_bytes(),
                                    );
                                }
                                Ok(_) => {
                                    // Ignore other message types from follower
                                }
                                Err(_) => break,
                            }
                        }
                    });
                }
                Err(error) if retryable_session_socket_accept_error(&error) => {
                    // Keep the bound pathname alive. In particular, unlinking on
                    // EMFILE converts a recoverable resource-pressure event into
                    // a permanent loss of the recorder control plane.
                    warn!(%error, "Transient session socket accept error; retrying");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => {
                    error!(%error, "Session socket accept error");
                    break;
                }
            }
        }
        clients.shutdown().await;
        let _ = std::fs::remove_file(path_clone);
    });

    Ok((
        session_socket,
        SessionSocketServer {
            path: path.clone(),
            shutdown_tx: Some(shutdown_tx),
            handle: Some(handle),
        },
    ))
}

struct SessionSocketServer {
    path: PathBuf,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl SessionSocketServer {
    /// Hand the socket to the next runner of the session
    /// (`specs/Live-Upgrades.md` § Stop and resume, step 5): stop accepting,
    /// close the listener and the followers' connections, and leave the path
    /// where it is, so the next runner finds no live server there and binds it.
    async fn release_without_unlink(&mut self) {
        // Neither `shutdown` nor `Drop` removes the path from here on.
        self.path = PathBuf::new();
        self.shutdown_tx.take();
        if let Some(handle) = self.handle.take() {
            // Aborting drops the listener and the follower tasks with it;
            // awaiting makes sure that has happened.
            handle.abort();
            let _ = handle.await;
        }
    }

    async fn shutdown(&mut self) {
        if let Some(shutdown_tx) = self.shutdown_tx.take() {
            let _ = shutdown_tx.send(());
        }
        if let Some(mut handle) = self.handle.take() {
            if timeout(Duration::from_secs(2), &mut handle).await.is_err() {
                warn!(path = %self.path.display(), "Session socket shutdown timed out; aborting server");
                handle.abort();
                let _ = handle.await;
            }
        }
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Drop for SessionSocketServer {
    fn drop(&mut self) {
        if let Some(shutdown_tx) = self.shutdown_tx.take() {
            let _ = shutdown_tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Execute the record command using the PassthroughRecorder API
///
/// This is a thin wrapper that converts CLI arguments to the PassthroughRecorder
/// configuration and runs the recorder. This demonstrates the intended use pattern
/// where the CLI is minimal and most logic lives in the reusable API.
///
/// This function is public to allow direct invocation from main.rs for headless
/// passthrough mode, bypassing expensive TuiDependencies initialization that isn't
/// needed in this code path.
#[cfg(unix)]
fn spawn_passthrough_lifecycle_shutdown(
    shutdown: ah_recorder::passthrough_recorder::PassthroughRecorderShutdown,
    parent_lifetime_bound: bool,
    stopped_because: Arc<std::sync::OnceLock<RecorderStop>>,
) -> Result<tokio::task::JoinHandle<()>> {
    let mut sigint = signal::unix::signal(signal::unix::SignalKind::interrupt())
        .context("Failed to set up passthrough SIGINT handler")?;
    let mut sigterm = signal::unix::signal(signal::unix::SignalKind::terminate())
        .context("Failed to set up passthrough SIGTERM handler")?;
    let mut sighup = signal::unix::signal(signal::unix::SignalKind::hangup())
        .context("Failed to set up passthrough SIGHUP handler")?;
    // SAFETY: getppid has no preconditions and only reads process metadata.
    let initial_parent_pid = unsafe { libc::getppid() };

    Ok(tokio::spawn(async move {
        let parent_exit = async move {
            if !parent_lifetime_bound {
                return future::pending::<&'static str>().await;
            }
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                // SAFETY: getppid has no preconditions and only reads process metadata.
                let current_parent_pid = unsafe { libc::getppid() };
                if current_parent_pid != initial_parent_pid {
                    return "parent exit";
                }
            }
        };

        let reason = tokio::select! {
            _ = sigint.recv() => "SIGINT",
            _ = sigterm.recv() => "SIGTERM",
            _ = sighup.recv() => "SIGHUP",
            reason = parent_exit => reason,
        };
        info!(reason, "Stopping passthrough recorder process tree");
        // Recorded before the shutdown, so the agent's exit it causes is read
        // as this recorder's stop (NI-OD5).
        let _ = stopped_because.set(RecorderStop::for_lifecycle_reason(reason));
        shutdown.shutdown();
    }))
}

/// Start the passthrough recorder's command-trace bridge with the session's
/// live Anti-Halting Monitor, and add the shim environment that makes the
/// agent's commands report to it to `env_vars`. `None` (logged) when the
/// bridge cannot start: the session is recorded unmonitored rather than not
/// at all.
/// Whether a PTY spawn of `name` runs `interpreter`: portable-pty resolves a
/// relative program against the child's working directory first, then the
/// first `PATH` entry it may execute (`CommandBuilder::search_path`), and
/// gives it `argv[0]` `name` — which is what `env` gives the interpreter it
/// finds with `execvp`, but only when both find the same file.
#[cfg(unix)]
fn pty_spawn_runs(
    name: &str,
    path: Option<&std::ffi::OsStr>,
    cwd: &Path,
    interpreter: &str,
) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let same_file =
        |candidate: &Path| match (std::fs::metadata(candidate), std::fs::metadata(interpreter)) {
            (Ok(found), Ok(wanted)) => found.dev() == wanted.dev() && found.ino() == wanted.ino(),
            _ => false,
        };
    let program = Path::new(name);
    if program.is_absolute() {
        return same_file(program);
    }
    let in_cwd = cwd.join(program);
    if in_cwd.exists() {
        return same_file(&in_cwd);
    }
    if name.contains('/') {
        return false;
    }
    let Some(path) = path else {
        return false;
    };
    for dir in std::env::split_paths(path) {
        let candidate = dir.join(program);
        let Ok(c_candidate) = std::ffi::CString::new(candidate.as_os_str().as_encoded_bytes())
        else {
            continue;
        };
        // SAFETY: a valid C string.
        if unsafe { libc::access(c_candidate.as_ptr(), libc::X_OK) } == 0 {
            return same_file(&candidate);
        }
    }
    false
}

#[cfg(not(unix))]
fn pty_spawn_runs(
    _name: &str,
    _path: Option<&std::ffi::OsStr>,
    _cwd: &Path,
    _interpreter: &str,
) -> bool {
    false
}

/// The session's `auto_background` takeover transport (Agent Notification
/// Channel M11 phase 2b, `ah-command-relay`): its socket, and the scoped
/// directory the socket lives in, which must outlive it.
struct TakeoverTransport {
    #[cfg(unix)]
    transport: Arc<ah_agents::RelayTakeover>,
    #[cfg(unix)]
    _socket: ah_core::task_manager_wire::ScopedSocketPath,
}

impl TakeoverTransport {
    /// The variables that run the agent's commands under the relay (added to
    /// the agent's environment with the shim's).
    fn agent_environment(&self) -> Vec<(String, String)> {
        #[cfg(unix)]
        {
            self.transport.agent_environment()
        }
        #[cfg(not(unix))]
        {
            Vec::new()
        }
    }

    /// The relay binary the agent's commands run as (each relay's `argv[0]`),
    /// for the activity record's process-tree feed (LU-M5).
    fn relay_program(&self) -> Option<String> {
        #[cfg(unix)]
        {
            self.transport.relay_path().to_str().map(str::to_owned)
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
}

/// Install the takeover transport in `setup` when its session's hung commands
/// can be taken over ([`ah_agents::LiveAntiHaltingSetup::takeover_interposition`]):
/// a takeover socket in a scoped recorder directory, and the relay binary
/// beside this executable. Without either, in-band conclusions are delivered
/// on the session's queue.
fn with_takeover_transport(
    setup: ah_agents::LiveAntiHaltingSetup,
) -> (ah_agents::LiveAntiHaltingSetup, Option<TakeoverTransport>) {
    let harness = match setup.takeover_interposition() {
        Ok(harness) => harness,
        Err(reason) => {
            debug!(%reason, "No auto_background takeover transport for this session");
            return (setup, None);
        }
    };
    #[cfg(unix)]
    {
        let Some(relay) = ah_agents::find_relay_binary() else {
            warn!(
                harness,
                "The ah-command-relay binary is not installed beside ah; hung foreground commands \
                 of this session are delivered on its queue instead of being taken over"
            );
            return (setup, None);
        };
        let socket = match allocate_scoped_recorder_socket("takeover-", "takeover.sock") {
            Ok(socket) => socket,
            Err(error) => {
                warn!(%error, "No takeover socket; hung commands are delivered on the queue");
                return (setup, None);
            }
        };
        match ah_agents::RelayTakeover::bind(socket.path(), relay) {
            Ok(transport) => {
                let transport = Arc::new(transport);
                info!(
                    harness,
                    socket = %socket.path().display(),
                    "Hung foreground commands of this session can be taken over (auto_background)"
                );
                (
                    setup.with_takeover(transport.clone()),
                    Some(TakeoverTransport {
                        transport,
                        _socket: socket,
                    }),
                )
            }
            Err(error) => {
                warn!(%error, "Could not bind the takeover socket; hung commands are delivered on the queue");
                (setup, None)
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = harness;
        (setup, None)
    }
}

async fn start_passthrough_anti_halting(
    setup: ah_agents::LiveAntiHaltingSetup,
    events: mpsc::UnboundedSender<SessionEvent>,
    agent_commands: broadcast::Sender<AgentCommandEvent>,
    env_vars: &mut Vec<(String, String)>,
) -> Option<(
    ah_core::task_manager_wire::ScopedSocketPath,
    CommandTraceBridge,
    Option<TakeoverTransport>,
)> {
    let socket = match allocate_scoped_recorder_socket("trace-", "cmdtrace.sock") {
        Ok(socket) => socket,
        Err(error) => {
            warn!(%error, "No command-trace socket for the live anti-halting monitor; commands are not monitored");
            return None;
        }
    };
    let (setup, takeover) = with_takeover_transport(setup);
    let session_id = setup.session_id().to_owned();
    let mut config = CommandTraceBridgeConfig::new(socket.path())
        .with_anti_halting(
            setup
                .with_session_events(events)
                .with_timeline_events(true)
                .with_agent_host(std::process::id()),
        )
        .with_agent_commands(AgentCommandsSetup {
            agent_host_pid: std::process::id(),
            session_id,
            events: agent_commands,
        });
    // A bridge the launcher set up for the session (the REST executor's, with
    // command tracing enabled) keeps receiving everything through a relay.
    if let Some(upstream) = env::var_os("AH_CMDTRACE_SOCKET").filter(|value| !value.is_empty()) {
        config = config.with_upstream(PathBuf::from(upstream));
    }
    // The monitor is fed directly, and the agent's commands
    // (`agent_commands`) feed the session's command spans when it exports;
    // nothing subscribes to the bridge's broadcast of every trace event.
    let (trace_events, _) = broadcast::channel::<CoreSessionEvent>(1);
    match CommandTraceBridge::start(config, trace_events).await {
        Ok(bridge) => {
            env_vars.extend(command_trace_shim_env_vars(socket.path(), None));
            if let Some(takeover) = &takeover {
                env_vars.extend(takeover.agent_environment());
            }
            info!(
                socket_path = %socket.path().display(),
                "Command trace bridge started for the live anti-halting monitor"
            );
            Some((socket, bridge, takeover))
        }
        Err(error) => {
            warn!(%error, "Failed to start the command trace bridge; commands are not monitored for stalls");
            None
        }
    }
}

/// Record one session event the live Anti-Halting Monitor produced
/// (`AntiHaltingResumeConfirmed`) with the session: in the AHR, where the
/// REST server's event replay and analytics read it, and to the daemon.
async fn record_anti_halting_event(
    session: &RecordingSession,
    daemon_client: &mut impl SessionEventSink,
    agent_event_idx: &mut u32,
    event: SessionEvent,
) {
    match write_session_event_record(session, &event, *agent_event_idx, EVENT_TAG_SESSION_INFO) {
        Ok(()) => *agent_event_idx = agent_event_idx.saturating_add(1),
        Err(error) => warn!(%error, "Failed to write an anti-halting session event to AHR"),
    }
    if let Err(error) = send_sse_event(daemon_client, event).await {
        warn!(%error, "Failed to forward an anti-halting session event to the daemon");
    }
}

/// The `SessionDeepResearchCompleted` event a recorder IPC notification
/// records (`specs/Public-Telemetry-Badges.md` § "Deep research briefs"),
/// attributed to the recording's own session. A recording without a session
/// id has no session to attribute the brief to, so the notification is
/// refused rather than recorded under an invented one.
fn deep_research_event(
    session_id: Option<&str>,
    provider: ah_rest_api_contract::DeepResearchProvider,
    brief_id: &str,
    completed_at: u64,
) -> std::result::Result<SessionEvent, String> {
    let session_id = session_id
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "this recording has no session to attribute the brief to".to_string())?;
    Ok(SessionEvent::session_deep_research_completed(
        session_id,
        provider,
        brief_id,
        completed_at,
    ))
}

/// The passthrough recording's typed event feed: the channel into the
/// [`ah_recorder::passthrough_recorder::PassthroughRecorder`]'s fusion buffer,
/// and the session's OpenTelemetry span bridge, which
/// [`forward_passthrough_session_event`] shows every event it records and
/// [`forward_captured_llm_requests`] hands the current turn to the capture
/// through (`specs/OpenTelemetry-Observability-Export.md`).
#[derive(Clone)]
struct PassthroughFeed {
    sender: mpsc::Sender<ah_recorder::passthrough_recorder::SessionEventFeed>,
    telemetry: Option<ah_recorder::RecorderTelemetry>,
    /// The recording's overload-resume rule (HD-AREQ6), shared by every
    /// clone of the feed: [`forward_passthrough_session_event`] runs each
    /// event through it, as `write_session_event_record` does on the
    /// foreground path.
    overload_resume: ah_recorder::overload_resume::OverloadResumeMonitor,
    /// When the proxy passed provider login refusals on (NI-AREQ3), not yet
    /// applied to the session's activity: the state feed's tick drains them
    /// ([`Self::take_login_rejections`]). Shared by every clone.
    login_rejections: std::sync::Arc<std::sync::Mutex<Vec<u64>>>,
}

impl PassthroughFeed {
    fn new(
        sender: mpsc::Sender<ah_recorder::passthrough_recorder::SessionEventFeed>,
        telemetry: Option<ah_recorder::RecorderTelemetry>,
    ) -> Self {
        Self {
            sender,
            telemetry,
            overload_resume: Default::default(),
            login_rejections: Default::default(),
        }
    }

    /// Note a login refusal the proxy passed on at `at_ms` (NI-AREQ3).
    fn note_login_rejected(&self, at_ms: u64) {
        self.login_rejections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(at_ms);
    }

    /// The login refusals noted since the last call, as activity signals.
    fn take_login_rejections(&self) -> Vec<ah_agent_activity::Signal> {
        std::mem::take(
            &mut *self.login_rejections.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        )
        .into_iter()
        .map(|at_ms| ah_agent_activity::Signal::LoginRejected { at_ms })
        .collect()
    }

    /// Run the feed's overload-resume rule under `config`
    /// (`[anti_halting.overload_resume]`, [`RecordArgs::overload_resume`]).
    fn with_overload_resume(
        mut self,
        config: ah_recorder::overload_resume::OverloadResumeConfig,
    ) -> Self {
        self.overload_resume = ah_recorder::overload_resume::OverloadResumeMonitor::new(config);
        self
    }
}

/// Ends the passthrough recording's span bridge however
/// [`execute_with_passthrough_api`] returns — an error, an early return or a
/// panic included — so its last turn and its session span are always emitted.
/// [`ah_recorder::RecorderTelemetry::finish`] is idempotent, so the explicit
/// call at session end comes first and this one does nothing then.
struct FinishTelemetryOnDrop(Option<ah_recorder::RecorderTelemetry>);

impl Drop for FinishTelemetryOnDrop {
    fn drop(&mut self) {
        if let Some(telemetry) = self.0.as_ref() {
            telemetry.finish();
        }
    }
}

// The passthrough-API recorder (`execute_with_passthrough_api`).
mod passthrough_execute;
pub use passthrough_execute::execute_with_passthrough_api;

impl PassthroughSessionEventForwarder {
    /// Wait, up to five seconds, for the events already handed to the
    /// forwarder to be written, so that [`Self::last_emitted_frame_seq`]
    /// covers them.
    async fn drain(&self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while self.sender.capacity() < self.sender.max_capacity()
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // The last event taken off the queue is being written.
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// DEC private mode numbers stripped from headless stdout by [`HeadlessPaneFilter`].
///
/// When `ah record --headless` mirrors PTY output to stdout (the tmux pane),
/// the agent's TUI enables mouse tracking and alternate screen modes via DEC
/// private mode sequences. Stripping these ensures:
///
/// 1. **Mouse tracking (9, 1000–1016):** tmux treats the pane as not having
///    mouse tracking, so its key-table bindings (MouseDrag1Pane → copy-mode,
///    WheelUp → scrollback) fire instead of being forwarded to the application.
///
/// 2. **Alternate screen (47, 1047, 1049):** the pane stays in primary screen
///    so tmux preserves scrollback history and `#{alternate_on}` remains 0.
///    This means WheelUpPane always enters copy-mode (critical for dead-pane
///    scroll) and text selection in copy-mode has scrollback content to show.
///    The switches are emulated rather than ignored: the leave redraws the
///    main screen saved at the switch (see [`HeadlessPaneFilter`]).
///
/// Ref: <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h2-Mouse-Tracking>
/// Ref: <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h2-The-Alternate-Screen-Buffer>
const HEADLESS_STRIPPED_MODES: &[&[u8]] = &[
    // Mouse tracking — prevents tmux from forwarding mouse events to the
    // application (key-table bindings handle drag/scroll instead).
    b"9",    // X10 compatibility mouse
    b"1000", // X11 Normal Mouse Mode
    b"1002", // Button Event Mouse Mode
    b"1003", // Any Event Mouse Mode
    b"1005", // UTF-8 Mouse Mode
    b"1006", // SGR Extended Mouse Mode
    b"1015", // URXVT Extended Mouse Mode
    b"1016", // SGR Pixel Mouse Mode
    // Alternate screen — keeps the pane in primary screen so tmux preserves
    // scrollback and #{alternate_on} stays 0 (WheelUpPane enters copy-mode
    // instead of sending C-Up to a dead pane).
    b"47",   // Alternate screen (old)
    b"1047", // Alternate screen (clear on switch)
    b"1049", // Alternate screen + save/restore cursor
];

/// Strips DEC private mode sequences listed in [`HEADLESS_STRIPPED_MODES`] from
/// a byte stream.
///
/// Sequences filtered:
///   `\x1b[?{mode}h`   — enable mode
///   `\x1b[?{mode}l`   — disable mode
/// where `{mode}` is any mode number in [`HEADLESS_STRIPPED_MODES`].
///
/// Combined forms like `\x1b[?1000;1006h` are also handled: if every mode
/// in the combined form is stripped the whole sequence is discarded;
/// if only some are stripped, the remaining modes are preserved.
///
/// The filter is stateful to handle sequences split across chunk boundaries.
///
/// **Alternate screen.** A stripped switch is emulated on the pane's one
/// screen, as [`ah_recorder::TerminalState`] does for the session viewer
/// (`specs/ah-agent-record.md` § 7.2, "Alternate screen"). The filter keeps a
/// model of the pane — a vt100 parser fed exactly the bytes it writes — and
/// saves the model's main screen at a switch to the alternate screen. At the
/// leave it writes the bytes that redraw that screen, in the leave's place in
/// the stream, so what the agent drew on the alternate screen (agy's "You are
/// currently not signed in" interstitial) is no longer on the pane, and the
/// agent's next output lands where it expects. The redraw begins with
/// `CSI H CSI J`, which tmux (`scroll-on-clear`, on by default) scrolls into
/// the pane's history, so the alternate screen's last frame stays reachable
/// in copy-mode, as the session viewer keeps it in its frame scrollback.
struct HeadlessPaneFilter {
    /// Pending bytes from an incomplete escape sequence at a chunk boundary.
    pending: Vec<u8>,
    /// The pane as the filter's output has drawn it. It needs no scrollback:
    /// only its visible screen is ever saved.
    pane: vt100::Parser,
    /// The pane's main screen saved at the agent's switch to the alternate
    /// screen, or `None` while the agent is on the main screen.
    main_screen_before_alternate: Option<ah_recorder::SavedMainScreen>,
}

/// An alternate-screen switch found in a stripped DEC private mode sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AlternateScreenSwitch {
    /// `CSI ? 1049 h`, `CSI ? 1047 h` or `CSI ? 47 h`.
    Enter,
    /// `CSI ? 1049 l`, `CSI ? 1047 l` or `CSI ? 47 l`.
    Leave,
}

/// The DEC private modes that switch between the main and alternate screens.
const ALTERNATE_SCREEN_MODES: &[&[u8]] = &[b"47", b"1047", b"1049"];

impl HeadlessPaneFilter {
    /// A filter for a pane of `rows` x `cols` cells that the filter's output
    /// starts drawing on (the recorder's PTY has the pane's size).
    fn new(rows: u16, cols: u16) -> Self {
        Self {
            pending: Vec::new(),
            pane: vt100::Parser::new(rows.max(1), cols.max(1), 0),
            main_screen_before_alternate: None,
        }
    }

    /// The pane, and the agent's PTY with it, now has `rows` x `cols` cells.
    fn resize(&mut self, rows: u16, cols: u16) {
        self.pane.screen_mut().set_size(rows.max(1), cols.max(1));
    }

    /// Process a chunk of data, appending filtered output to `out`.
    ///
    /// DEC private mode sequences for modes in [`HEADLESS_STRIPPED_MODES`] are
    /// removed; all other bytes pass through unchanged, and an
    /// alternate-screen leave adds the redraw of the saved main screen in its
    /// place. Incomplete sequences at the end of a chunk are buffered and
    /// resolved when the next chunk arrives.
    fn filter_chunk(&mut self, data: &[u8], out: &mut Vec<u8>) {
        // `out[fed..]` is output the pane model has not been fed yet; it is
        // fed before each switch is handled, so the model is at the switch.
        let mut fed = out.len();
        for &byte in data {
            if !self.pending.is_empty() {
                self.pending.push(byte);
                match self.classify_pending() {
                    PendingState::Incomplete => {
                        // Keep buffering — we haven't seen enough to decide.
                    }
                    PendingState::StrippedSequence(switch) => {
                        // Entire sequence consists of stripped modes → discard.
                        self.pending.clear();
                        if let Some(switch) = switch {
                            self.switch_screen(switch, out, &mut fed);
                        }
                    }
                    PendingState::MixedSequence(reconstructed, switch) => {
                        // Some modes are stripped, some aren't. Keep the rest.
                        out.extend_from_slice(&reconstructed);
                        self.pending.clear();
                        if let Some(switch) = switch {
                            self.switch_screen(switch, out, &mut fed);
                        }
                    }
                    PendingState::NotStrippedSequence => {
                        // Not a DEC private mode we care about → flush as-is.
                        out.extend_from_slice(&self.pending);
                        self.pending.clear();
                    }
                }
            } else if byte == 0x1b {
                // Start of a potential escape sequence.
                self.pending.push(byte);
            } else {
                out.push(byte);
            }
        }
        self.pane.process(&out[fed..]);
    }

    /// Emulate an alternate-screen switch at the end of `out`, with
    /// `out[..*fed]` already fed to the pane model. A second switch before a
    /// leave keeps the first saved screen, and a leave without a switch
    /// changes nothing, as on a terminal.
    fn switch_screen(&mut self, switch: AlternateScreenSwitch, out: &mut Vec<u8>, fed: &mut usize) {
        self.pane.process(&out[*fed..]);
        *fed = out.len();
        match switch {
            AlternateScreenSwitch::Enter => {
                if self.main_screen_before_alternate.is_none() {
                    self.main_screen_before_alternate =
                        Some(ah_recorder::SavedMainScreen::save(self.pane.screen()));
                }
            }
            AlternateScreenSwitch::Leave => {
                if let Some(saved) = self.main_screen_before_alternate.take() {
                    out.extend_from_slice(&saved.redraw(self.pane.screen()));
                }
            }
        }
    }

    /// Flush any pending bytes to `out`.
    ///
    /// Call this when no more data will arrive (e.g. end of stream) to ensure
    /// buffered bytes from a partial escape sequence are not silently dropped.
    #[cfg(test)]
    fn flush_pending(&mut self, out: &mut Vec<u8>) {
        self.pane.process(&self.pending);
        out.extend_from_slice(&self.pending);
        self.pending.clear();
    }

    /// Classify the current `pending` buffer.
    ///
    /// Expected sequence shape: `\x1b [ ? <digits-and-semicolons> <h|l>`
    fn classify_pending(&self) -> PendingState {
        let p = &self.pending;
        // We need at least ESC + '[' + '?' = 3 bytes.
        if p.len() < 2 {
            return PendingState::Incomplete;
        }
        if p[1] != b'[' {
            // Not a CSI sequence — flush immediately.
            return PendingState::NotStrippedSequence;
        }
        if p.len() < 3 {
            return PendingState::Incomplete;
        }
        if p[2] != b'?' {
            // CSI but not DEC private mode — flush.
            return PendingState::NotStrippedSequence;
        }
        // Now we have `\x1b[?` — read digits and semicolons until we see
        // a terminator or an unexpected character.
        let body = &p[3..];
        if body.is_empty() {
            return PendingState::Incomplete;
        }
        // Check body bytes.
        for (i, &ch) in body.iter().enumerate() {
            match ch {
                b'0'..=b'9' | b';' => {
                    // Still in the parameter string — keep buffering.
                }
                b'h' | b'l' => {
                    // Terminator reached. Parse mode numbers.
                    let params = &body[..i];
                    return Self::classify_modes(params, ch);
                }
                _ => {
                    // Unexpected character — not a sequence we handle.
                    return PendingState::NotStrippedSequence;
                }
            }
        }
        // Reached end of body without a terminator.
        // Guard against unbounded buffering: real DEC private mode sequences
        // have at most a handful of mode numbers (rarely >20 bytes of
        // parameters). If we've buffered significantly more, assume garbage.
        if body.len() > 64 {
            return PendingState::NotStrippedSequence;
        }
        PendingState::Incomplete
    }

    /// Given the parameter bytes and terminator of a `\x1b[?...h/l` sequence,
    /// determine whether all modes are in [`HEADLESS_STRIPPED_MODES`].
    fn classify_modes(params: &[u8], terminator: u8) -> PendingState {
        if params.is_empty() {
            // `\x1b[?h` or `\x1b[?l` with no mode number — weird, pass through.
            return PendingState::NotStrippedSequence;
        }
        let mut all_stripped = true;
        let mut any_stripped = false;
        let mut switch = None;
        let mut kept_modes: Vec<&[u8]> = Vec::new();

        for mode in params.split(|&b| b == b';') {
            if mode.is_empty() {
                continue;
            }
            if HEADLESS_STRIPPED_MODES.contains(&mode) {
                any_stripped = true;
                if ALTERNATE_SCREEN_MODES.contains(&mode) {
                    switch = Some(if terminator == b'h' {
                        AlternateScreenSwitch::Enter
                    } else {
                        AlternateScreenSwitch::Leave
                    });
                }
            } else {
                all_stripped = false;
                kept_modes.push(mode);
            }
        }

        if all_stripped && any_stripped {
            PendingState::StrippedSequence(switch)
        } else if any_stripped {
            // Mixed: reconstruct `\x1b[?<kept-modes>h/l`.
            let mut reconstructed = Vec::with_capacity(4 + kept_modes.len() * 5);
            reconstructed.extend_from_slice(b"\x1b[?");
            for (i, mode) in kept_modes.iter().enumerate() {
                if i > 0 {
                    reconstructed.push(b';');
                }
                reconstructed.extend_from_slice(mode);
            }
            reconstructed.push(terminator);
            PendingState::MixedSequence(reconstructed, switch)
        } else {
            // No stripped modes at all — not our concern.
            PendingState::NotStrippedSequence
        }
    }
}

/// Result of classifying bytes buffered in [`HeadlessPaneFilter::pending`].
enum PendingState {
    /// Not enough bytes yet to determine the sequence type.
    Incomplete,
    /// The complete sequence consists entirely of stripped modes — discard it,
    /// emulating the alternate-screen switch among them, if any.
    StrippedSequence(Option<AlternateScreenSwitch>),
    /// The sequence contained a mix of stripped and non-stripped modes.
    /// The `Vec<u8>` is the reconstructed sequence with only non-stripped modes;
    /// the switch is the alternate-screen switch among the stripped ones.
    MixedSequence(Vec<u8>, Option<AlternateScreenSwitch>),
    /// The buffered bytes contain no stripped modes — flush them.
    NotStrippedSequence,
}

/// Whether `key` toggles the headless overlay (`--overlay-key`, F`overlay_key`)
/// rather than going to the agent. The overlay is drawn on the recorder's
/// stdout, so it exists only when stdout is a terminal; otherwise the key is
/// the agent's like any other (`specs/ah-agent-record.md` § 7.2).
fn is_headless_overlay_toggle(
    key: &crossterm::event::KeyEvent,
    overlay_key: u8,
    stdout_is_terminal: bool,
) -> bool {
    stdout_is_terminal && key.code == crossterm::event::KeyCode::F(overlay_key)
}

/// The headless recorder's copy of the agent's output on its own stdout.
///
/// Everything the recorder does to that copy is for a terminal, normally a
/// tmux pane: the [`HeadlessPaneFilter`] keeps the pane on its main screen,
/// and at the end [`Self::write_teardown`] restores the pane's modes and
/// re-dumps a full-screen agent's frames into the dead pane. A stdout that is
/// not a terminal (a pipe or a file, as a one-shot launch's caller reads) is
/// the caller's result, so it gets the agent's bytes unchanged and nothing
/// after them (`specs/CLI/direct-launchers.md` § "One-shot launches end after
/// the answer", `specs/ah-agent-record.md` § 7.2).
enum HeadlessMirror {
    /// stdout is a terminal: the copy is filtered for the pane.
    Pane(Box<HeadlessPaneFilter>),
    /// stdout is not a terminal: the copy is the agent's bytes, verbatim.
    Verbatim,
}

impl HeadlessMirror {
    /// The mirror for a stdout that is a terminal (`stdout_is_terminal`) of
    /// `rows` x `cols` cells, or that is not one.
    fn new(stdout_is_terminal: bool, rows: u16, cols: u16) -> Self {
        if stdout_is_terminal {
            Self::Pane(Box::new(HeadlessPaneFilter::new(rows, cols)))
        } else {
            Self::Verbatim
        }
    }

    /// The agent's PTY, and the pane with it, now has `rows` x `cols` cells.
    fn resize(&mut self, rows: u16, cols: u16) {
        if let Self::Pane(filter) = self {
            filter.resize(rows, cols);
        }
    }

    /// Append to `out` what the mirror writes for the agent's output `data`.
    fn mirror_chunk(&mut self, data: &[u8], out: &mut Vec<u8>) {
        match self {
            Self::Pane(filter) => filter.filter_chunk(data, out),
            Self::Verbatim => out.extend_from_slice(data),
        }
    }

    /// Write what the mirror leaves on stdout after the agent has ended.
    ///
    /// On a pane: the agent may have been killed (SIGKILL) or crashed without
    /// leaving the alternate screen, and tmux would then still think the pane
    /// is in alternate screen mode: the frame dump would go to the alternate
    /// buffer (no scrollback), and WheelUpPane would see `alternate_on=1` and
    /// send C-Up to the dead pane (a no-op) instead of entering copy-mode.
    /// So the pane leaves the alternate screen (DEC private mode 1049), mouse
    /// tracking goes off (so tmux's drag-to-select and wheel bindings work on
    /// the dead pane) and the scrolling region is reset. Then, when the agent
    /// drew frames (`frames.frame_scrollback_line_count() > 0`), the captured
    /// frames are dumped so the dead pane's primary screen fills with
    /// scrollable content; a line-oriented agent never draws a frame, and its
    /// output is already in tmux's native scrollback.
    ///
    /// Anywhere else: nothing.
    ///
    /// Ref: https://invisible-island.net/xterm/ctlseqs/ctlseqs.html
    fn write_teardown(&self, out: &mut impl Write, frames: &TerminalState) {
        if matches!(self, Self::Verbatim) {
            return;
        }
        // Leave alternate screen (DEC private mode 1049).
        let _ = out.write_all(b"\x1b[?1049l");
        // Disable all mouse tracking modes.
        let _ = out.write_all(b"\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l");
        // Reset scrolling region to full screen.
        let _ = out.write_all(b"\x1b[r");

        let fs_count = frames.frame_scrollback_line_count();
        if fs_count > 0 {
            let total = frames.total_output_lines_in_memory();
            for i in 0..total {
                let _ = writeln!(out, "{}", frames.line_content(InMemoryLineIndex(i)));
            }
            info!(
                frame_scrollback_lines = fs_count,
                total_lines = total,
                "Dumped frame scrollback to stdout for scrollable dead pane"
            );
        }
        let _ = out.flush();
    }
}

/// Receive the next message for a `tokio::select!` arm, and stop firing once
/// the channel is closed.
///
/// `UnboundedReceiver::recv` answers `None` at once, and on every later call,
/// when all its senders are gone. An arm that ignores `None` then wins every
/// turn of the loop and spins a core while the session is quiet; the session
/// file watcher's arm did exactly that. The channels routed through this keep
/// a sender for the recorder's whole run today, so for them this is a guard
/// against a sender being moved later. After the close this logs once, clears
/// `open`, and waits forever, so the arm only ever yields `Some`.
async fn recv_until_closed<T>(
    rx: &mut mpsc::UnboundedReceiver<T>,
    open: &mut bool,
    channel: &'static str,
) -> Option<T> {
    if *open {
        if let Some(message) = rx.recv().await {
            return Some(message);
        }
        *open = false;
        debug!(
            channel,
            "channel closed; the recorder stops receiving from it"
        );
    }
    std::future::pending().await
}

#[cfg(test)]
mod recv_until_closed_tests {
    use super::*;

    /// How many times a `select!` loop over a closed channel and a timer
    /// that fires once, after `quiet`, turns before the timer fires.
    async fn turns_while_quiet(guarded: bool, quiet: Duration) -> usize {
        let (tx, mut rx) = mpsc::unbounded_channel::<u32>();
        drop(tx);
        let mut open = true;
        let deadline = tokio::time::sleep(quiet);
        tokio::pin!(deadline);
        let mut turns = 0usize;
        loop {
            turns += 1;
            if guarded {
                tokio::select! {
                    _ = &mut deadline => return turns,
                    message = recv_until_closed(&mut rx, &mut open, "test") => {
                        if let Some(_message) = message {}
                    }
                }
            } else {
                tokio::select! {
                    _ = &mut deadline => return turns,
                    message = rx.recv() => {
                        if let Some(_message) = message {}
                    }
                }
            }
        }
    }

    /// A closed channel's arm stops firing: the loop waits for its other arms
    /// instead of spinning on `None`, the shape that held quiet recorders at
    /// one to two cores.
    #[tokio::test]
    async fn a_closed_channel_does_not_spin_the_select_loop() {
        let quiet = Duration::from_millis(100);
        // The hazard this guards against: the plain arm wins every turn.
        let spinning = turns_while_quiet(false, quiet).await;
        assert!(
            spinning > 100,
            "a plain recv() arm on a closed channel turned {spinning} times"
        );
        let waiting = turns_while_quiet(true, quiet).await;
        assert!(
            waiting <= 3,
            "recv_until_closed let the loop turn {waiting} times"
        );
    }
}

// The TUI recorder (`execute`).
mod tui_execute;
pub use tui_execute::execute;

/// How a recorder ends when its agent ended because the recorder was asked
/// to stop it over its task-manager connection (`ah session stop`, a
/// `TaskManagerMessage::Signal`): the run was interrupted, and `ah agent
/// record` exits with [`Self::code`], the conventional status of a process
/// ended by [`Self::signal`] (`128 + N`: 143 for `SIGTERM`, 130 for `SIGINT`,
/// 129 for `SIGHUP`, 137 for `SIGKILL`), whatever the agent itself exited
/// with (`specs/CLI/server.md` § "Signals and exit status", REC-AREQ1).
///
/// The code is the stop signal's, not the agent's: an agent may trap the
/// signal and exit with any code of its own (or 0), or be killed by the
/// supervisor's `SIGKILL` once its grace has run out, and neither says why
/// the run ended. The session row is not decided here: an operator's
/// `stopped` is kept (`specs/Session-Activity-States.md` § How an execution
/// ends, decision 1), and a launch's settlement reads this end as no failure
/// of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestedStopExit {
    /// The signal number the stop request carried (the first, when it was
    /// escalated).
    pub signal: u32,
    /// `128 + signal`, the status `ah agent record` exits with.
    pub code: i32,
}

impl RequestedStopExit {
    /// The end of a run stopped on request with `signal`.
    pub fn for_signal(signal: u32) -> Self {
        // Signal numbers are small; saturate rather than wrap a malformed one.
        let code = i32::try_from(signal).map_or(i32::MAX, |signal| signal.saturating_add(128));
        Self { signal, code }
    }
}

impl std::fmt::Display for RequestedStopExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Process interrupted by a requested stop ({}): exit status {}",
            signal_display_name(self.signal),
            self.code
        )
    }
}

impl std::error::Error for RequestedStopExit {}

/// The conventional name of the POSIX signal `number` a stop request
/// carries, or `signal N` for one without a name here. The numbers are the
/// ones the task-manager wire carries, the same on Linux and macOS.
fn signal_display_name(number: u32) -> String {
    match number {
        1 => "SIGHUP".to_string(),
        2 => "SIGINT".to_string(),
        9 => "SIGKILL".to_string(),
        15 => "SIGTERM".to_string(),
        other => format!("signal {other}"),
    }
}

/// What the recorder's run returns for how its agent ended.
///
/// - A user who closed the recorder (`esc_exit_requested`) gets success.
/// - An agent whose exit was never observed is a failure.
/// - A stop requested over the task-manager connection
///   (`task_manager_stop_signal`) ends with [`RequestedStopExit`], whatever
///   the agent exited with.
/// - Otherwise exit 0 is success and any other code is reported as
///   `Process exited with non-zero status: N` (the recorder exits 1).
fn validate_recorded_process_exit(
    exited: bool,
    esc_exit_requested: bool,
    task_manager_stop_signal: Option<u32>,
    process_exit_code: Option<u32>,
) -> Result<()> {
    if esc_exit_requested {
        return Ok(());
    }
    if !exited {
        anyhow::bail!("Process did not exit cleanly");
    }
    if let Some(signal) = task_manager_stop_signal {
        return Err(RequestedStopExit::for_signal(signal).into());
    }
    match process_exit_code {
        Some(0) => Ok(()),
        Some(code) => anyhow::bail!("Process exited with non-zero status: {code}"),
        None => anyhow::bail!("Process exited without a status code"),
    }
}

#[cfg(test)]
mod recorded_process_exit_tests {
    use super::{RequestedStopExit, validate_recorded_process_exit};

    #[test]
    fn zero_exit_status_is_success() {
        validate_recorded_process_exit(true, false, None, Some(0)).expect("zero exit succeeds");
    }

    #[test]
    fn nonzero_exit_status_is_failure() {
        let error = validate_recorded_process_exit(true, false, None, Some(42))
            .expect_err("nonzero exit fails");

        assert!(
            error.to_string().contains("non-zero status: 42"),
            "{error:?}"
        );
    }

    #[test]
    fn missing_exit_event_is_failure() {
        let error = validate_recorded_process_exit(false, false, None, None)
            .expect_err("missing exit fails");

        assert!(
            error.to_string().contains("did not exit cleanly"),
            "{error:?}"
        );
    }

    #[test]
    fn esc_requested_exit_preserves_user_abort_behavior() {
        validate_recorded_process_exit(true, true, None, None)
            .expect("user-requested exit succeeds");
    }

    /// REC-AREQ1: a stop requested over the task-manager connection reports
    /// the run interrupted with the stop signal's conventional code, whatever
    /// the agent exited with: its own 143, a trapped 0 or 3, or the
    /// supervisor's `SIGKILL` (137) after the grace.
    #[test]
    fn requested_stop_reports_the_stop_signals_conventional_code() {
        for agent_exit in [Some(143), Some(0), Some(3), Some(137)] {
            let error = validate_recorded_process_exit(true, false, Some(15), agent_exit)
                .expect_err("a requested stop is reported as interrupted");
            assert_eq!(
                error.downcast_ref::<RequestedStopExit>(),
                Some(&RequestedStopExit {
                    signal: 15,
                    code: 143
                }),
                "agent exit {agent_exit:?}: {error:?}"
            );
            assert_eq!(
                error.to_string(),
                "Process interrupted by a requested stop (SIGTERM): exit status 143"
            );
        }
        for (signal, code) in [(1, 129), (2, 130), (9, 137), (31, 159)] {
            let error = validate_recorded_process_exit(true, false, Some(signal), Some(0))
                .expect_err("a requested stop is reported as interrupted");
            assert_eq!(
                error.downcast_ref::<RequestedStopExit>().map(|exit| exit.code),
                Some(code),
                "signal {signal}: {error:?}"
            );
        }
        assert_eq!(RequestedStopExit::for_signal(u32::MAX).code, i32::MAX);
    }

    #[test]
    fn requested_stop_still_requires_an_observed_exit() {
        let missing = validate_recorded_process_exit(false, false, Some(15), None)
            .expect_err("a requested stop still requires an observed process exit");
        assert!(
            missing.downcast_ref::<RequestedStopExit>().is_none(),
            "{missing:?}"
        );
        assert!(
            missing.to_string().contains("did not exit cleanly"),
            "{missing:?}"
        );
    }

    #[test]
    fn a_user_close_wins_over_a_requested_stop() {
        validate_recorded_process_exit(true, true, Some(15), Some(143))
            .expect("closing the recorder is the user's own end");
    }
}

#[cfg(all(test, unix))]
mod recorded_child_termination_tests {
    use super::{
        RECORDED_CHILD_TERMINATION_GRACE_PERIOD, arm_recorded_child_termination,
        force_recorded_child_termination,
    };
    use ah_recorder::{PtyEvent, PtyRecorder, PtyRecorderConfig, RecordingSession};
    use std::io::Write as _;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::time::{Duration, timeout};

    struct ProcessGroupGuard {
        pid: u32,
        armed: bool,
    }

    impl Drop for ProcessGroupGuard {
        fn drop(&mut self) {
            if self.armed {
                let _ = ah_recorder::signal_pty_process(self.pid, libc::SIGKILL);
            }
        }
    }

    fn process_exists(pid: u32) -> bool {
        let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    fn create_log(test_name: &str) -> (std::fs::File, std::path::PathBuf) {
        let directory = std::path::PathBuf::from("target/test-logs/ah-tui-record-lifecycle");
        std::fs::create_dir_all(&directory).expect("create recorder lifecycle test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let path = directory.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        let file = std::fs::File::create(&path).expect("create recorder lifecycle test log");
        (file, path)
    }

    fn log_hint(path: &std::path::Path) -> String {
        let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", path.display())
    }

    /// Python stands in only for the private control receiver: real PTY, fork,
    /// signal handlers and the production recorder force-stop function remain.
    /// The receiver delays retirement to make a wrongly broadcast USR1 visible.
    #[tokio::test]
    async fn forced_recorded_stop_signals_only_supervisor() {
        let (mut log, log_path) = create_log("forced_recorded_stop_signals_only_supervisor");
        let scratch = tempfile::tempdir().expect("fixture directory");
        let marker = scratch.path().join("agent-received-usr1");
        let script = r#"
import os, signal, sys, time
r, w = os.pipe()
child = os.fork()
if child == 0:
    os.close(r)
    signal.signal(signal.SIGUSR1, lambda *_: open(sys.argv[1], 'w').close())
    os.write(w, b'x')
    while True: signal.pause()
os.close(w)
os.read(r, 1)
def stop(*_):
    time.sleep(.3)
    os.kill(child, signal.SIGKILL)
    os.waitpid(child, 0)
    sys.exit(37)
# Blocked before READY and then waited for: a signal sent right after READY
# would otherwise be lost between the interpreter's last look and the pause.
signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGUSR1})
print('READY', flush=True)
signal.sigwait({signal.SIGUSR1})
stop()
"#;
        let (mut recorder, rx) = PtyRecorder::spawn(
            "python3",
            &[
                "-c".into(),
                script.into(),
                marker.to_string_lossy().into_owned(),
            ],
            PtyRecorderConfig::default(),
        )
        .expect("spawn PTY control fixture");
        let pid = recorder.child_pid().expect("PTY leader PID");
        let mut guard = ProcessGroupGuard { pid, armed: true };
        let writer = recorder.take_writer();
        let (capture, killer, _) = recorder.start_capture_and_get_killer();
        let mut session = RecordingSession::new(writer, capture, killer, rx, None, None);
        let mut output = Vec::new();
        timeout(Duration::from_secs(5), async {
            loop {
                match session.next_event().await {
                    Some(PtyEvent::Data(bytes)) => {
                        output.extend_from_slice(&bytes);
                        if output.windows(5).any(|part| part == b"READY") {
                            break;
                        }
                    }
                    other => panic!("fixture readiness: {other:?}; {}", log_hint(&log_path)),
                }
            }
        })
        .await
        .expect("fixture readiness timeout");
        force_recorded_child_termination(&mut session, Some(pid), true);
        let code = timeout(Duration::from_secs(5), async {
            loop {
                match session.next_event().await {
                    Some(PtyEvent::Exit { code, .. }) => break code,
                    Some(PtyEvent::Data(bytes)) => output.extend_from_slice(&bytes),
                    Some(PtyEvent::Resize { .. }) => {}
                    other => panic!("fixture exit: {other:?}; {}", log_hint(&log_path)),
                }
            }
        })
        .await
        .expect("fixture exit timeout");
        guard.armed = false;
        writeln!(
            log,
            "code={code:?}, output={}",
            String::from_utf8_lossy(&output)
        )
        .expect("log output");
        assert_eq!(code, Some(37), "{}", log_hint(&log_path));
        assert!(
            !marker.exists(),
            "USR1 reached the agent group; {}",
            log_hint(&log_path)
        );
    }

    /// A graceful stop goes to the supervisor alone, which fans it out once.
    /// The stand-in supervisor forwards TERM to its agent the way the real one
    /// signals every member; the agent counts what it receives. Signalling
    /// the supervisor's whole group delivered a second TERM to the agent.
    #[tokio::test]
    async fn graceful_recorded_stop_reaches_the_agent_once() {
        let (mut log, log_path) = create_log("graceful_recorded_stop_reaches_the_agent_once");
        let scratch = tempfile::tempdir().expect("fixture directory");
        let received = scratch.path().join("agent-term-count");
        let script = r#"
import os, signal, sys, time
r, w = os.pipe()
child = os.fork()
if child == 0:
    os.close(r)
    def count(*_):
        with open(sys.argv[1], 'a') as f: f.write('TERM\n')
    signal.signal(signal.SIGTERM, count)
    os.write(w, b'x')
    while True: signal.pause()
os.close(w)
os.read(r, 1)
def stop(*_):
    # Apart in time, so two deliveries cannot merge into one pending TERM.
    time.sleep(.3)
    os.kill(child, signal.SIGTERM)
    time.sleep(.3)
    os.kill(child, signal.SIGKILL)
    os.waitpid(child, 0)
    sys.exit(35)
# Blocked before READY and then waited for, so a signal sent right after
# READY is not lost.
signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM})
print('READY', flush=True)
signal.sigwait({signal.SIGTERM})
stop()
"#;
        let (mut recorder, rx) = PtyRecorder::spawn(
            "python3",
            &[
                "-c".into(),
                script.into(),
                received.to_string_lossy().into_owned(),
            ],
            PtyRecorderConfig::default(),
        )
        .expect("spawn PTY supervisor stand-in");
        let pid = recorder.child_pid().expect("PTY leader PID");
        let mut guard = ProcessGroupGuard { pid, armed: true };
        let writer = recorder.take_writer();
        let (capture, killer, _) = recorder.start_capture_and_get_killer();
        let mut session = RecordingSession::new(writer, capture, killer, rx, None, None);
        let mut output = Vec::new();
        timeout(Duration::from_secs(5), async {
            loop {
                match session.next_event().await {
                    Some(PtyEvent::Data(bytes)) => {
                        output.extend_from_slice(&bytes);
                        if output.windows(5).any(|part| part == b"READY") {
                            break;
                        }
                    }
                    other => panic!("fixture readiness: {other:?}; {}", log_hint(&log_path)),
                }
            }
        })
        .await
        .expect("fixture readiness timeout");
        let mut deadline = None;
        arm_recorded_child_termination(&mut session, Some(pid), 15, &mut deadline);
        let code = timeout(Duration::from_secs(5), async {
            loop {
                match session.next_event().await {
                    Some(PtyEvent::Exit { code, .. }) => break code,
                    Some(PtyEvent::Data(bytes)) => output.extend_from_slice(&bytes),
                    Some(PtyEvent::Resize { .. }) => {}
                    other => panic!("fixture exit: {other:?}; {}", log_hint(&log_path)),
                }
            }
        })
        .await
        .expect("fixture exit timeout");
        guard.armed = false;
        let count = std::fs::read_to_string(&received).unwrap_or_default().lines().count();
        writeln!(
            log,
            "code={code:?}, agent TERM count={count}, output={}",
            String::from_utf8_lossy(&output)
        )
        .expect("log output");
        assert_eq!(code, Some(35), "{}", log_hint(&log_path));
        assert_eq!(count, 1, "agent TERM count; {}", log_hint(&log_path));
    }

    /// Closing a tmux pane sends SIGHUP. A child that ignores it must keep the
    /// recorder alive until the bounded deadline and then be force-killed.
    #[tokio::test]
    async fn sighup_ignoring_recorded_child_is_force_killed_after_grace_window() {
        let (mut log, log_path) =
            create_log("sighup-ignoring-recorded-child-is-force-killed-after-grace-window");
        writeln!(
            log,
            "fixture=PTY child ignores HUP TERM INT and publishes READY"
        )
        .expect("write fixture log");

        let script = "trap '' HUP TERM INT; printf 'READY\\n'; while :; do sleep 30; done";
        let (mut recorder, rx) = PtyRecorder::spawn(
            "sh",
            &["-c".to_string(), script.to_string()],
            PtyRecorderConfig::default(),
        )
        .unwrap_or_else(|error| {
            panic!("spawn stubborn PTY child: {error}; {}", log_hint(&log_path))
        });
        let pid = recorder
            .child_pid()
            .unwrap_or_else(|| panic!("PTY child has no pid; {}", log_hint(&log_path)));
        let mut guard = ProcessGroupGuard { pid, armed: true };
        writeln!(log, "child_pid={pid}").expect("write child pid");

        let pty_writer = recorder.take_writer();
        let (capture, killer, _controller) = recorder.start_capture_and_get_killer();
        let mut session = RecordingSession::new(pty_writer, capture, killer, rx, None, None);
        let mut output = Vec::new();
        timeout(Duration::from_secs(3), async {
            loop {
                match session.next_event().await {
                    Some(PtyEvent::Data(bytes)) => {
                        output.extend_from_slice(&bytes);
                        if output.windows(b"READY".len()).any(|window| window == b"READY") {
                            break;
                        }
                    }
                    Some(PtyEvent::Error(error)) => panic!(
                        "PTY failed before readiness: {error}; {}",
                        log_hint(&log_path)
                    ),
                    Some(PtyEvent::Exit { code, .. }) => panic!(
                        "PTY child exited before readiness with {code:?}; {}",
                        log_hint(&log_path)
                    ),
                    Some(PtyEvent::Resize { .. }) => {}
                    None => panic!(
                        "PTY event stream closed before readiness; {}",
                        log_hint(&log_path)
                    ),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("PTY child did not become ready; {}", log_hint(&log_path)));

        let mut deadline = None;
        let armed_at = tokio::time::Instant::now();
        arm_recorded_child_termination(&mut session, Some(pid), 1, &mut deadline);
        let first_deadline = deadline.expect("SIGHUP must arm an escalation deadline");
        assert_eq!(
            first_deadline.1,
            1,
            "deadline lost its originating SIGHUP; {}",
            log_hint(&log_path)
        );
        assert!(
            first_deadline.0 >= armed_at + RECORDED_CHILD_TERMINATION_GRACE_PERIOD,
            "SIGHUP grace window was shortened; {}",
            log_hint(&log_path)
        );
        arm_recorded_child_termination(&mut session, Some(pid), 15, &mut deadline);
        assert_eq!(
            deadline,
            Some(first_deadline),
            "a repeated graceful signal moved the escalation deadline; {}",
            log_hint(&log_path)
        );
        assert!(
            process_exists(pid),
            "fixture did not ignore graceful signals; {}",
            log_hint(&log_path)
        );

        tokio::time::sleep_until(first_deadline.0).await;
        force_recorded_child_termination(&mut session, Some(pid), false);
        let exit_code = timeout(Duration::from_secs(3), async {
            loop {
                match session.next_event().await {
                    Some(PtyEvent::Exit { code, .. }) => break code,
                    Some(PtyEvent::Error(error)) => panic!(
                        "PTY failed during forced termination: {error}; {}",
                        log_hint(&log_path)
                    ),
                    Some(PtyEvent::Data(_)) | Some(PtyEvent::Resize { .. }) => {}
                    None => panic!(
                        "PTY event stream closed without exit after SIGKILL; {}",
                        log_hint(&log_path)
                    ),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("PTY child survived SIGKILL; {}", log_hint(&log_path)));
        assert!(
            !process_exists(pid),
            "recorded child remained after the exit event; {}",
            log_hint(&log_path)
        );
        guard.armed = false;
        session
            .finalize()
            .await
            .unwrap_or_else(|error| panic!("finalize recording: {error}; {}", log_hint(&log_path)));
        writeln!(log, "exit_code={exit_code:?}\nresult=ok").expect("write lifecycle result");
    }
}

#[cfg(all(test, unix))]
mod recorder_ipc_socket_tests {
    use super::{allocate_scoped_recorder_socket, setup_recorder_ipc_socket};
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Shortest SYMLINK-FREE directory these socket-budget fixtures can root
    /// themselves in.
    ///
    /// The tests below exercise the portable `sockaddr_un::sun_path` budget
    /// (108 bytes on Linux, 104 on macOS/BSD — see `man 7 unix` and
    /// `/usr/include/sys/un.h`), so every byte the ROOT consumes is a byte the
    /// fixture cannot spend on the path shape it is trying to prove. That is
    /// why they root in `/tmp` rather than `tempfile::tempdir()`, whose macOS
    /// default (`$TMPDIR` = `/var/folders/<xx>/<hash>/T/`) is ~50 bytes on its
    /// own.
    ///
    /// `/tmp` itself cannot be used verbatim: on macOS it is a symlink to
    /// `/private/tmp`, and
    /// `ah_core::task_manager_wire::validate_scoped_socket_directory`
    /// deliberately rejects symlinked path components — it stats with
    /// `symlink_metadata`, so a symlink fails the `is_dir` check by design
    /// (that check is what stops a scoped socket directory from being
    /// redirected by a hostile symlink). Canonicalizing resolves that to
    /// `/private/tmp` on macOS while leaving `/tmp` untouched on Linux, so the
    /// fixture stays correct on both without hardcoding either spelling.
    fn short_socket_test_root() -> std::path::PathBuf {
        std::fs::canonicalize("/tmp").expect("canonicalize /tmp as the socket-budget test root")
    }

    struct EnvGuard {
        key: &'static str,
        old_value: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn preserve(key: &'static str) -> Self {
            Self {
                key,
                old_value: std::env::var_os(key),
            }
        }

        fn set_path(key: &'static str, value: &std::path::Path) -> Self {
            let guard = Self::preserve(key);
            std::env::set_var(key, value);
            guard
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            if let Some(value) = self.old_value.as_ref() {
                std::env::set_var(self.key, value);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target/test-logs/recorder-ipc-socket");
            std::fs::create_dir_all(&dir).expect("create log directory");
            let named = tempfile::Builder::new()
                .prefix(&format!("{test_name}-"))
                .suffix(".log")
                .tempfile_in(&dir)
                .expect("create unique recorder socket test log");
            let (file, path) = named.keep().expect("persist recorder socket test log");
            Self { file, path }
        }

        fn write_line(&mut self, line: impl AsRef<str>) {
            writeln!(self.file, "{}", line.as_ref()).expect("write test log");
        }

        fn failure_hint(&self) -> String {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            format!("full test log: {} ({size} bytes)", self.path.display())
        }
    }

    async fn assert_recorder_socket_setup(
        socket_base: &std::path::Path,
        expect_preferred_base: bool,
        log: &mut TestLog,
    ) {
        std::fs::create_dir_all(socket_base).expect("create socket base");
        log.write_line(format!("socket_base={}", socket_base.display()));
        log.write_line(format!(
            "direct_candidate_bytes={}",
            socket_base.join("recorder.sock").as_os_str().as_bytes().len()
        ));

        let _socket_dir = EnvGuard::set_path("AH_SOCKET_DIR", socket_base);
        let _recorder_socket_env = EnvGuard::preserve("AH_RECORDER_IPC_SOCKET");
        // The setup also advertises the daemon spawn route
        // (`ah_server::daemon_spawn_route`); keep it out of the test process.
        let _spawn_route_env = [
            ah_server::daemon_spawn_route::SPAWN_SOCKET_ENV,
            ah_server::daemon_spawn_route::SPAWN_OWNER_PID_ENV,
            ah_server::daemon_spawn_route::SPAWN_PID_FILE_ENV,
        ]
        .map(EnvGuard::preserve);
        let current_byte_offset = Arc::new(AtomicU64::new(0));
        let setup_result = setup_recorder_ipc_socket(current_byte_offset).await;
        if let Err(error) = setup_result.as_ref() {
            log.write_line(format!("setup_error={error:#}"));
        }
        let (scoped_path, socket_path, server, _ipc_rx) = setup_result
            .unwrap_or_else(|error| panic!("setup recorder IPC: {error}; {}", log.failure_hint()));
        log.write_line(format!("socket_path={}", socket_path.display()));
        log.write_line(format!(
            "socket_path_bytes={}",
            socket_path.as_os_str().as_bytes().len()
        ));

        let socket_env = std::env::var_os("AH_RECORDER_IPC_SOCKET")
            .expect("AH_RECORDER_IPC_SOCKET should be set");
        assert_eq!(
            std::path::PathBuf::from(socket_env),
            socket_path,
            "{}",
            log.failure_hint()
        );
        assert_eq!(
            socket_path.starts_with(socket_base),
            expect_preferred_base,
            "unexpected recorder socket base selection; {}",
            log.failure_hint()
        );
        assert!(
            socket_path.as_os_str().as_bytes().len() < 100,
            "recorder IPC socket path should fit portable Unix socket budget: {}; {}",
            socket_path.display(),
            log.failure_hint()
        );
        let socket_metadata = std::fs::metadata(&socket_path).unwrap_or_else(|error| {
            panic!(
                "stat bound recorder socket: {error}; {}",
                log.failure_hint()
            )
        });
        assert!(
            socket_metadata.file_type().is_socket(),
            "setup must reach a real Unix socket bind; {}",
            log.failure_hint()
        );
        let scoped_directory =
            scoped_path.path().parent().expect("scoped socket path parent").to_path_buf();
        let directory_mode = std::fs::metadata(&scoped_directory)
            .expect("scoped socket directory metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            directory_mode,
            0o700,
            "scoped recorder socket directory must be owner-only; {}",
            log.failure_hint()
        );

        server.shutdown().await;
        drop(scoped_path);
        assert!(
            !scoped_directory.exists(),
            "dropping the recorder socket owner must clean its directory; {}",
            log.failure_hint()
        );
    }

    /// Verifies every generated recorder-side socket consumer uses the scoped
    /// allocator, relocates a near-limit base, binds a real socket, and removes
    /// its private directory when the owner is dropped.
    ///
    /// @tag recorder
    /// @tag ipc
    /// @tag regression
    #[tokio::test]
    async fn recorder_generated_socket_consumers_use_scoped_allocator() {
        const PORTABLE_SOCKET_LIMIT: usize = 100;

        let _env_lock = ENV_LOCK.lock().await;
        let mut log = TestLog::new("recorder_generated_socket_consumers_use_scoped_allocator");
        let tmp = tempfile::Builder::new()
            .prefix("ah-tui-generated-sockets-")
            .tempdir_in(short_socket_test_root())
            .expect("create generated-socket test root");
        let component_len = (PORTABLE_SOCKET_LIMIT - 1)
            .checked_sub(tmp.path().as_os_str().as_bytes().len() + "recorder.sock".len() + 2)
            .expect("short canonical temp root leaves room for a path component");
        let socket_base = tmp.path().join("g".repeat(component_len));
        std::fs::create_dir(&socket_base).expect("create generated-socket base");
        log.write_line(format!("socket_base={}", socket_base.display()));

        let _socket_dir = EnvGuard::set_path("AH_SOCKET_DIR", &socket_base);
        let mut scopes = Vec::new();
        let mut scoped_directories = Vec::new();
        for (directory_prefix, socket_file_name) in [
            ("rec-", "recorder.sock"),
            ("notify-", "events.sock"),
            ("trace-", "cmdtrace.sock"),
        ] {
            let scope = allocate_scoped_recorder_socket(directory_prefix, socket_file_name)
                .unwrap_or_else(|error| {
                    panic!(
                        "allocate {socket_file_name}: {error:#}; {}",
                        log.failure_hint()
                    )
                });
            let socket_path = scope.path().to_path_buf();
            let scoped_directory =
                socket_path.parent().expect("scoped socket parent").to_path_buf();
            log.write_line(format!(
                "socket_file_name={socket_file_name} socket_path={} bytes={}",
                socket_path.display(),
                socket_path.as_os_str().as_bytes().len()
            ));

            assert!(
                !socket_path.starts_with(&socket_base),
                "{socket_file_name} must relocate its complete nested path; {}",
                log.failure_hint()
            );
            assert!(
                socket_path.as_os_str().as_bytes().len() < PORTABLE_SOCKET_LIMIT,
                "{socket_file_name} must fit the portable byte budget; {}",
                log.failure_hint()
            );

            let listener = ah_core::task_manager_ipc::IpcListener::bind(&socket_path)
                .unwrap_or_else(|error| {
                    panic!(
                        "bind {socket_file_name} at {}: {error}; {}",
                        socket_path.display(),
                        log.failure_hint()
                    )
                });
            let metadata =
                std::fs::symlink_metadata(&socket_path).expect("bound generated socket metadata");
            assert!(
                metadata.file_type().is_socket(),
                "{socket_file_name} must reach a real Unix socket bind; {}",
                log.failure_hint()
            );
            drop(listener);

            scoped_directories.push(scoped_directory);
            scopes.push(scope);
        }

        drop(scopes);
        for scoped_directory in scoped_directories {
            assert!(
                !scoped_directory.exists(),
                "dropping a generated socket owner must clean {}; {}",
                scoped_directory.display(),
                log.failure_hint()
            );
        }
    }

    /// Verifies recorder setup preserves a short configured socket base, binds
    /// a real Unix socket, and cleans up the private socket directory.
    ///
    /// @tag recorder
    /// @tag ipc
    #[tokio::test]
    async fn recorder_ipc_socket_setup_preserves_short_socket_dir() {
        let _env_lock = ENV_LOCK.lock().await;
        let mut log = TestLog::new("recorder_ipc_socket_setup_preserves_short_socket_dir");
        let tmp = tempfile::Builder::new()
            .prefix("ah-tui-rec-short-")
            .tempdir_in(short_socket_test_root())
            .expect("create short test root");
        let socket_base = tmp.path().join("sockets");

        assert_recorder_socket_setup(&socket_base, true, &mut log).await;
    }

    /// Reproduces the defect where the direct recorder path fit but the nested
    /// randomized path exceeded the portable Unix socket limit.
    ///
    /// @tag recorder
    /// @tag ipc
    /// @tag regression
    #[tokio::test]
    async fn recorder_ipc_socket_setup_relocates_near_limit_socket_dir() {
        const PORTABLE_SOCKET_LIMIT: usize = 100;

        let _env_lock = ENV_LOCK.lock().await;
        let mut log = TestLog::new("recorder_ipc_socket_setup_relocates_near_limit_socket_dir");
        let tmp = tempfile::Builder::new()
            .prefix("ah-tui-rec-near-")
            .tempdir_in(short_socket_test_root())
            .expect("create near-limit test root");
        let component_len = (PORTABLE_SOCKET_LIMIT - 1)
            .checked_sub(tmp.path().as_os_str().as_bytes().len() + "recorder.sock".len() + 2)
            .expect("short canonical temp root leaves room for a path component");
        let socket_base = tmp.path().join("x".repeat(component_len));
        let direct_candidate = socket_base.join("recorder.sock");
        log.write_line(format!("direct_candidate={}", direct_candidate.display()));
        assert_eq!(
            direct_candidate.as_os_str().as_bytes().len(),
            PORTABLE_SOCKET_LIMIT - 1,
            "fixture must put the direct candidate just below the portable limit; {}",
            log.failure_hint()
        );

        assert_recorder_socket_setup(&socket_base, false, &mut log).await;
    }

    /// Verifies recorder setup still relocates an obviously overlong socket
    /// base and reaches a real Unix socket bind.
    ///
    /// @tag recorder
    /// @tag ipc
    #[tokio::test]
    async fn recorder_ipc_socket_setup_relocates_long_socket_dir() {
        let _env_lock = ENV_LOCK.lock().await;
        let mut log = TestLog::new("recorder_ipc_socket_setup_relocates_long_socket_dir");
        let tmp = tempfile::tempdir().expect("tempdir");
        let long_component = "deep-recorder-ipc-root-".repeat(8);
        let socket_base = tmp.path().join(long_component).join("sockets");

        assert_recorder_socket_setup(&socket_base, false, &mut log).await;
    }
}

/// Execute the branch-points command
pub async fn execute_branch_points(args: BranchPointsArgs) -> Result<()> {
    info!(
        session = %args.session,
        format = %args.format,
        "Extracting branch points from recording"
    );

    // For now, assume the session argument is a path to an .ahr file
    let ahr_path = std::path::PathBuf::from(&args.session);

    if !ahr_path.exists() {
        anyhow::bail!("Recording file not found: {}", args.session);
    }

    // Create branch points from the recording
    let branch_points = ah_recorder::create_branch_points(&ahr_path, None)
        .context("Failed to create branch points from recording")?;

    // Debug: print information about the results
    debug!("AHR file: {:?}", ahr_path);
    debug!("Found {} branch points", branch_points.items.len());

    // Output in the requested format
    match args.format.as_str() {
        "json" => output_json(&branch_points)?,
        "md" => output_markdown(&branch_points)?,
        "csv" => output_csv(&branch_points)?,
        _ => {
            anyhow::bail!("Unsupported output format: {}", args.format);
        }
    }

    Ok(())
}

/// Output branch points in JSON format
#[allow(clippy::disallowed_methods)]
fn output_json(branch_points: &ah_recorder::BranchPointsResult) -> Result<()> {
    use serde_json::json;

    let items: Vec<serde_json::Value> = branch_points
        .items
        .iter()
        .enumerate()
        .map(|(idx, item)| match item {
            ah_recorder::InterleavedItem::Line(line) => {
                json!({
                    "kind": "line",
                    "index": idx,
                    "text": line
                })
            }
            ah_recorder::InterleavedItem::Snapshot(snapshot) => {
                json!({
                    "kind": "snapshot",
                    "ts_ns": snapshot.ts_ns,
                    "label": snapshot.label,
                    "anchor_byte": snapshot.anchor_byte,
                    "line": snapshot.line.as_usize(),
                    "column": snapshot.column.as_usize()
                })
            }
        })
        .collect();

    let output = json!({
        "total_bytes": branch_points.total_bytes,
        "items": items
    });

    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

/// Output branch points in Markdown format
#[allow(clippy::disallowed_methods)]
fn output_markdown(branch_points: &ah_recorder::BranchPointsResult) -> Result<()> {
    println!("# Branch Points");
    println!("Total bytes processed: {}", branch_points.total_bytes);
    println!();

    for (idx, item) in branch_points.items.iter().enumerate() {
        match item {
            ah_recorder::InterleavedItem::Line(line) => {
                println!("**Line {}**: {}", idx, line);
            }
            ah_recorder::InterleavedItem::Snapshot(snapshot) => {
                let label = snapshot.label.as_deref().unwrap_or("unnamed");
                println!(
                    "📸 **Snapshot {}**: {} (line {}, column {})",
                    snapshot.anchor_byte,
                    label,
                    snapshot.line.as_usize() + 1,
                    snapshot.column.as_usize() + 1
                );
            }
        }
    }

    Ok(())
}

/// Output branch points in CSV format
#[allow(clippy::disallowed_methods)]
fn output_csv(branch_points: &ah_recorder::BranchPointsResult) -> Result<()> {
    // CSV header
    println!("kind,index_or_id,text_or_label,line,column");

    for (idx, item) in branch_points.items.iter().enumerate() {
        match item {
            ah_recorder::InterleavedItem::Line(line) => {
                // Escape quotes in text
                let escaped_text = line.replace("\"", "\"\"");
                println!("line,{},\"{}\",,", idx, escaped_text);
            }
            ah_recorder::InterleavedItem::Snapshot(snapshot) => {
                let label = snapshot.label.as_deref().unwrap_or("");
                let escaped_label = label.replace("\"", "\"\"");
                println!(
                    "snapshot,{},\"{}\",{},{}",
                    snapshot.anchor_byte,
                    escaped_label,
                    snapshot.line.as_usize() + 1,
                    snapshot.column.as_usize() + 1
                );
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod runner_manifest_tests {
    use super::{
        RecordArgs, RuntimeRootPinStatus, pin_runner_runtime_root_for_manifest,
        write_runner_manifest,
    };
    use clap::Parser;
    use serde_json::Value;
    use std::io::Write;
    use std::sync::Mutex;
    use std::time::SystemTime;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// A runner that hands its session over leaves the files its successor
    /// reads (its own manifest, the session's agent file) and returns the ones
    /// only it needs (the claim of its generation, the manifest of the one
    /// before), for it to delete once the successor is confirmed; the guard
    /// then deletes nothing on drop.
    #[test]
    fn a_hand_over_returns_the_files_the_successor_does_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let agent_file = dir.path().join("s.agent.json");
        let manifest = dir.path().join("s.2.json");
        let claim = dir.path().join("s.2.claim");
        let previous = dir.path().join("s.json");
        for path in [&agent_file, &manifest, &claim, &previous] {
            std::fs::write(path, "x").unwrap();
        }
        let mut guard = super::RunnerFilesGuard {
            paths: vec![
                agent_file.clone(),
                manifest.clone(),
                claim.clone(),
                previous.clone(),
            ],
            kept_for_successor: vec![agent_file.clone(), manifest.clone()],
        };
        assert_eq!(guard.hand_over(), vec![claim.clone(), previous.clone()]);
        drop(guard);
        assert!(agent_file.exists() && manifest.exists() && claim.exists() && previous.exists());
    }

    struct EnvGuard {
        key: &'static str,
        old_value: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &std::path::Path) -> Self {
            let old_value = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, old_value }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            if let Some(value) = self.old_value.as_ref() {
                std::env::set_var(self.key, value);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let mut dir = std::env::temp_dir();
            dir.push("ah_tui_logs");
            std::fs::create_dir_all(&dir).expect("create log directory");

            let timestamp =
                SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
            let file_name = format!(
                "{}_{}_{}.log",
                test_name,
                std::process::id(),
                timestamp.as_nanos()
            );
            dir.push(file_name);
            let file = std::fs::File::create(&dir).expect("create test log");
            Self { file, path: dir }
        }

        fn failure_hint(&self) -> String {
            format!("full test log: {}", self.path.display())
        }
    }

    /// A recorded session's runner gets its manifest at the default path,
    /// names the agent file beside it in the child's environment once, and
    /// removes both when it exits; an explicit manifest is the caller's and is
    /// kept (`specs/Live-Upgrades.md` § Detecting a pending upgrade).
    #[test]
    fn a_recorded_session_settles_its_manifest_and_agent_file() {
        let _env_lock = ENV_LOCK.lock().expect("env lock");
        let dir = tempfile::tempdir().expect("tempdir");
        let _socket_dir = EnvGuard::set("AH_SOCKET_DIR", dir.path());
        // A `claude` the agent's environment would resolve, so that a runner
        // that mistook its `ah` command for the agent would record one.
        let home = dir.path().join("home");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        #[cfg(unix)]
        ah_test_process_tree::write_executable(bin.join("claude"), "#!/bin/sh\n").unwrap();
        let _home = EnvGuard::set("_AH_TEST_HOME", &home);
        let path_env = format!("PATH={}", bin.display());
        let mut args = RecordArgs::parse_from([
            "record",
            "--session-id",
            "demo/session",
            "--agent-software",
            "claude",
            "--env",
            &path_env,
            "--env",
            "AH_CLAUDE_BINARY=",
            std::env::current_exe().unwrap().to_str().unwrap(),
        ]);
        let given = args.env_vars.clone();
        let guard = super::settle_runner_files(&mut args).expect("default-path files are placed");
        let manifest = dir.path().join("runners").join("demo%2Fsession.json");
        assert_eq!(args.runner_manifest.as_deref(), Some(manifest.as_path()));
        let agent_file = dir.path().join("runners").join("demo%2Fsession.agent.json");
        let assignment = format!("AH_RUNNER_AGENT_FILE={}", agent_file.display());
        let settled = [given.clone(), vec![assignment.clone()]].concat();
        assert_eq!(args.env_vars, settled);
        // The command is this process's own executable, standing for `ah`:
        // the inner launch records the agent, so the runner only creates the
        // claim it will write.
        assert_eq!(std::fs::metadata(&agent_file).unwrap().len(), 0);

        assert!(
            super::settle_runner_files(&mut args).is_none(),
            "settled once"
        );
        assert_eq!(args.env_vars, settled);

        // A runner nested inside this session's runner leaves its files be.
        {
            let _nested = EnvGuard::set("AH_RUNNER_AGENT_FILE", &agent_file);
            let mut nested =
                RecordArgs::parse_from(["record", "--session-id", "demo/session", "true"]);
            assert!(super::settle_runner_files(&mut nested).is_none());
            assert!(nested.runner_manifest.is_none() && nested.env_vars.is_empty());
        }

        write_runner_manifest(&args, &RuntimeRootPinStatus::NotConfigured).expect("manifest");
        std::fs::write(&agent_file, b"{}").unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
        assert_eq!(
            written["agent_file"],
            serde_json::json!(agent_file),
            "{written:#}"
        );
        // The manifest names the runner process by its start time as well as
        // its pid (`specs/Live-Upgrades.md` § Stop and resume, step 5), so a
        // pid another process now holds is not mistaken for the runner.
        #[cfg(target_os = "linux")]
        {
            let ticks = written["process_start_ticks"]
                .as_u64()
                .expect("a real runner manifest carries process_start_ticks");
            let pid = written["pid"].as_u64().expect("pid") as u32;
            assert!(crate::runner_adopt::process_is_alive(pid, Some(ticks)));
            assert!(
                !crate::runner_adopt::process_is_alive(pid, Some(ticks + 1)),
                "a pid that started at another time is a different process"
            );
        }
        drop(guard);
        assert!(
            !manifest.exists() && !agent_file.exists(),
            "removed on exit"
        );

        let explicit = dir.path().join("explicit.json");
        let mut args = RecordArgs::parse_from([
            "record",
            "--session-id",
            "s2",
            "--runner-manifest",
            explicit.to_str().unwrap(),
            "true",
        ]);
        // The manifest stays where the caller named it; the agent file is the
        // session's, in the runners directory, and the runner removes it.
        let guard = super::settle_runner_files(&mut args).expect("the agent file is placed");
        assert_eq!(args.runner_manifest.as_deref(), Some(explicit.as_path()));
        let agent_file = dir.path().join("runners").join("s2.agent.json");
        assert_eq!(
            args.env_vars,
            [format!("AH_RUNNER_AGENT_FILE={}", agent_file.display())]
        );
        // Its command (`true`) is not `ah` and names no agent: the runner
        // records nothing and closes the claim, so no `ah` under it takes it.
        assert_eq!(std::fs::read(&agent_file).unwrap(), b"{}\n");
        std::fs::write(&explicit, b"{}").unwrap();
        drop(guard);
        assert!(explicit.exists() && !agent_file.exists());

        let mut unrecorded = RecordArgs::parse_from(["record", "true"]);
        assert!(super::settle_runner_files(&mut unrecorded).is_none());
        assert!(unrecorded.runner_manifest.is_none() && unrecorded.env_vars.is_empty());
    }

    /// A runner whose command is the agent itself records it, resolved from
    /// the environment the agent will have: the last `--env PATH=` wins.
    #[cfg(unix)]
    #[test]
    fn a_runner_that_spawns_the_agent_records_it() {
        let _env_lock = ENV_LOCK.lock().expect("env lock");
        let dir = tempfile::tempdir().expect("tempdir");
        let _socket_dir = EnvGuard::set("AH_SOCKET_DIR", dir.path());
        // No preferred directory of the real home may outrank the test's `PATH`.
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let _home = EnvGuard::set("_AH_TEST_HOME", &home);
        let stale = dir.path().join("stale-bin");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let store = dir.path().join("store-claude");
        ah_test_process_tree::write_executable(&store, "#!/bin/sh\n").unwrap();
        std::os::unix::fs::symlink(&store, bin.join("claude")).unwrap();
        ah_test_process_tree::write_executable(stale.join("claude"), "#!/bin/sh\n").unwrap();
        let stale_path = format!("PATH={}", stale.display());
        let path = format!("PATH={}", bin.display());
        let mut args = RecordArgs::parse_from([
            "record",
            "--session-id",
            "direct",
            "--agent-software",
            "claude",
            "--agent-version",
            "2.1.320",
            "--env",
            &stale_path,
            "--env",
            &path,
            // Not the dev shell's override: the test's `PATH` decides.
            "--env",
            "AH_CLAUDE_BINARY=",
            "claude",
        ]);
        let _guard = super::settle_runner_files(&mut args).expect("placed");
        let record = ah_agents::agent_record::AgentRecord::read(
            &dir.path().join("runners").join("direct.agent.json"),
        )
        .expect("the runner recorded the agent");
        assert_eq!(record.canonical_executable, store.canonicalize().unwrap());
        assert_eq!(record.version.as_deref(), Some("2.1.320"));
        assert_eq!(
            record.resolution.path.as_deref(),
            Some(bin.display().to_string().as_str())
        );
    }

    #[test]
    fn runner_manifest_marks_gc_unpinned_when_expected_runtime_pin_fails() {
        let _env_lock = ENV_LOCK.lock().expect("env lock");
        let mut log =
            TestLog::new("runner_manifest_marks_gc_unpinned_when_expected_runtime_pin_fails");
        let temp = tempfile::tempdir().expect("tempdir");
        let manifest_path = temp.path().join("runner.json");
        let activation_store = temp.path().join("activation-store-file");
        let runtime_root = temp.path().join("runtime-root");
        let runtime_gc_root = temp.path().join("runtime-root.gc");
        std::fs::create_dir_all(&runtime_root).expect("runtime root");
        std::fs::write(&activation_store, b"not a directory").expect("activation store blocker");
        std::fs::write(&runtime_gc_root, b"package-manager live root")
            .expect("runtime gc root placeholder");

        let _activation_store_guard = EnvGuard::set("AH_ACTIVATION_STORE", &activation_store);
        let _runtime_root_guard = EnvGuard::set("AH_RUNTIME_ROOT", &runtime_root);
        let _runtime_gc_root_guard = EnvGuard::set("AH_RUNTIME_GC_ROOT", &runtime_gc_root);

        let args = RecordArgs::parse_from([
            "record",
            "--session-id",
            "session-runtime-pin-failure",
            "--runner-manifest",
            manifest_path.to_str().expect("manifest path utf8"),
            "true",
        ]);
        let (pin_guard, status) = pin_runner_runtime_root_for_manifest(&args);
        assert!(
            pin_guard.is_none(),
            "pinning should fail before creating a live guard; {}",
            log.failure_hint()
        );
        let RuntimeRootPinStatus::GcUnpinned { reason } = &status else {
            panic!(
                "expected gc_unpinned pin status, got {status:?}; {}",
                log.failure_hint()
            );
        };
        writeln!(log.file, "pin_failure_reason={reason}").expect("write test log");
        assert!(
            reason.contains(activation_store.to_string_lossy().as_ref()),
            "reason should name the failed activation store; reason={reason}; {}",
            log.failure_hint()
        );

        write_runner_manifest(&args, &status).expect("write runner manifest");
        let manifest: Value = serde_json::from_str(
            &std::fs::read_to_string(&manifest_path).expect("read runner manifest"),
        )
        .expect("parse runner manifest");
        assert_eq!(
            manifest["runtime_root_pin"]["status"],
            "gc_unpinned",
            "runner manifest should record machine-readable unpinned status: {manifest:#}; {}",
            log.failure_hint()
        );
        assert!(
            manifest["runtime_root_pin"]["reason"]
                .as_str()
                .is_some_and(|raw| raw.contains(activation_store.to_string_lossy().as_ref())),
            "runner manifest should record unpinned reason: {manifest:#}; {}",
            log.failure_hint()
        );
    }
}

#[cfg(test)]
mod esc_action_tests {
    use super::{EscAction, resolve_esc_action};
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    use std::io::Write;
    use std::time::SystemTime;

    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let mut dir = std::env::temp_dir();
            dir.push("ah_tui_logs");
            std::fs::create_dir_all(&dir).expect("create log directory");

            let timestamp =
                SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
            let file_name = format!(
                "{}_{}_{}.log",
                test_name,
                std::process::id(),
                timestamp.as_nanos()
            );
            dir.push(file_name);
            let file = std::fs::File::create(&dir).expect("create log file");
            Self { file, path: dir }
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    #[test]
    fn esc_prioritizes_dismissing_task_overlay() {
        let mut log = TestLog::new("esc_prioritizes_dismissing_task_overlay");
        let action = resolve_esc_action(true, true, true);
        let _ = writeln!(log.file, "action={action:?}");
        assert_eq!(action, EscAction::DismissTaskEntryOverlay);
    }

    #[test]
    fn esc_exits_search_before_forwarding_or_exit() {
        let mut log = TestLog::new("esc_exits_search_before_forwarding_or_exit");
        let action = resolve_esc_action(false, true, true);
        let _ = writeln!(log.file, "action={action:?}");
        assert_eq!(action, EscAction::ExitSearch);
    }

    /// An already-exited agent: ESC closes the recorder (nothing to forward to).
    #[test]
    fn esc_exits_recorder_when_agent_already_exited() {
        let mut log = TestLog::new("esc_exits_recorder_when_agent_already_exited");
        let action = resolve_esc_action(false, false, true);
        let _ = writeln!(log.file, "action={action:?}");
        assert_eq!(action, EscAction::ExitRecorder);
    }

    /// HL22 of the Host-Home Launch Composition milestones (the operator's
    /// decision of 2026-10-30): while the agent runs, ESC is the agent's on
    /// every press. `resolve_esc_action` keeps no state between presses, so a
    /// first, a second and a third ESC in quick succession all resolve to
    /// `ForwardToAgent`: nothing in the recorder arms on a forwarded ESC and
    /// no double press closes it. The real-PTY half is
    /// `recorder_delivers_keys_to_the_agent_pty` and the real-TUI tests in
    /// `crates/ah-cli/tests/recorder_terminal_input_e2e.rs`.
    #[test]
    fn every_esc_reaches_a_running_agent() {
        let mut log = TestLog::new("every_esc_reaches_a_running_agent");
        for press in 1..=3 {
            let action = resolve_esc_action(false, false, false);
            let _ = writeln!(log.file, "press {press} -> {action:?}");
            assert_eq!(action, EscAction::ForwardToAgent, "press {press}");
        }
    }

    /// Exhaustive test: all 8 combinations of the 3 boolean inputs. ESC
    /// leaves the agent only for the recorder's own overlay or search, or
    /// when there is no agent left.
    #[test]
    fn esc_action_exhaustive_truth_table() {
        let mut log = TestLog::new("esc_action_exhaustive_truth_table");

        for bits in 0u8..8 {
            let overlay = bits & 0b100 != 0;
            let search = bits & 0b010 != 0;
            let exited = bits & 0b001 != 0;

            let action = resolve_esc_action(overlay, search, exited);
            let expected = if overlay {
                EscAction::DismissTaskEntryOverlay
            } else if search {
                EscAction::ExitSearch
            } else if exited {
                EscAction::ExitRecorder
            } else {
                EscAction::ForwardToAgent
            };

            let _ = writeln!(
                log.file,
                "overlay={overlay}, search={search}, exited={exited} → {action:?} \
                 (expected {expected:?})"
            );
            assert_eq!(
                action, expected,
                "mismatch at bits={bits:03b}: overlay={overlay}, search={search}, exited={exited}"
            );
        }
    }

    fn key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> KeyEvent {
        KeyEvent {
            code,
            modifiers,
            kind,
            state: KeyEventState::NONE,
        }
    }

    /// `keys:close-session-to-dashboard` is F10 by default; ESC, other
    /// function keys and modified F10 are not it. In the live recorder it is a
    /// follower of the leader (`specs/ah-agent-record.md` §6.0.5): the
    /// leader-mode status row and the command palette name it with the
    /// leader, and the status row no longer carries the bare-key hint
    /// " F10 Close session " of before (LRK-AREQ5). (The live key router, which
    /// also drops key releases, is `SwitchableSession::handle_live_key`,
    /// tested in `tests/live_recorder_leader_key.rs`.)
    #[test]
    fn f10_closes_the_session_as_a_follower_of_the_leader() {
        use crate::live_keys::{leader_followers, palette_entries};
        use crate::settings::{KeyboardOperation, KeymapConfig};
        let mut log = TestLog::new("f10_closes_the_session_as_a_follower_of_the_leader");
        let keymap = KeymapConfig::default();
        let press = KeyEventKind::Press;
        let none = KeyModifiers::NONE;
        let cases = [
            (key(KeyCode::F(10), none, press), true),
            (key(KeyCode::Esc, none, press), false),
            (key(KeyCode::F(1), none, press), false),
            (key(KeyCode::F(9), none, press), false),
            (key(KeyCode::Char('q'), none, press), false),
            (key(KeyCode::F(10), KeyModifiers::SHIFT, press), false),
        ];
        for (event, expected) in cases {
            let closes = keymap.matches(KeyboardOperation::CloseSessionToDashboard, &event);
            let _ = writeln!(log.file, "{event:?} -> {closes}");
            assert_eq!(closes, expected, "{event:?}");
        }
        let followers = leader_followers(&keymap);
        let _ = writeln!(log.file, "followers={followers:?}");
        assert!(
            followers.iter().any(|f| f == "F10 Close session"),
            "{followers:?}"
        );
        let available = crate::live_keys::LiveCommandAvailability {
            inbox: false,
            recorded_changes: true,
            account_popup: false,
            new_conversation: true,
        };
        let close = palette_entries(&keymap, available, crate::live_keys::LeaderForm::Plain)
            .into_iter()
            .find(|e| e.operation == KeyboardOperation::CloseSessionToDashboard)
            .expect("the palette lists close session");
        assert_eq!(close.keys, "Ctrl+6 F10");
    }
}

#[cfg(test)]
mod shim_snapshot_gate_tests {
    use super::{
        AgentCommandTracker, CodexRenderedToolBlockDetector, CopilotNativeFileToolMarkerDetector,
        ExpectedToolSnapshot, GeminiRenderedToolBlockDetector, GooseRenderedToolBlockDetector,
        ShimSnapshotGate, ShimSnapshotGateDecision, TerminalToolMarkerKind,
        pop_expected_tool_snapshot, push_expected_tool_snapshot, scan_dir_for_shim_lib,
        should_defer_tool_result_to_copilot_terminal_marker,
        terminal_marker_expected_mismatch_reason, terminal_marker_matches_expected_tool_snapshot,
        tool_result_snapshot_execution_id,
    };
    use ah_recorder::TerminalState;
    use std::collections::VecDeque;
    use std::io::Write;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};
    use std::time::SystemTime;

    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let mut dir = std::env::temp_dir();
            dir.push("ah_tui_logs");
            std::fs::create_dir_all(&dir).expect("create log directory");

            let timestamp =
                SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
            let file_name = format!(
                "{}_{}_{}.log",
                test_name,
                std::process::id(),
                timestamp.as_nanos()
            );
            dir.push(file_name);
            let file = std::fs::File::create(&dir).expect("create log file");
            Self { file, path: dir }
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    #[test]
    fn gate_accepts_distinct_executions_from_existing_pending_batch() {
        let mut log = TestLog::new("gate_accepts_distinct_executions_from_existing_pending_batch");
        let pending = AtomicUsize::new(3);
        let mut gate = ShimSnapshotGate::default();

        let first = gate.try_accept_expected("exec-1", &pending);
        let second = gate.try_accept_expected("exec-2", &pending);
        let third = gate.try_accept_expected("exec-3", &pending);

        let _ = writeln!(
            log.file,
            "first={first:?} second={second:?} third={third:?} pending={}",
            pending.load(std::sync::atomic::Ordering::SeqCst)
        );
        assert_eq!(
            first,
            ShimSnapshotGateDecision::Accepted {
                pending_remaining: 2
            }
        );
        assert_eq!(
            second,
            ShimSnapshotGateDecision::Accepted {
                pending_remaining: 1
            }
        );
        assert_eq!(
            third,
            ShimSnapshotGateDecision::Accepted {
                pending_remaining: 0
            }
        );
    }

    #[test]
    fn gate_rejects_duplicate_execution_without_consuming_pending() {
        let mut log = TestLog::new("gate_rejects_duplicate_execution_without_consuming_pending");
        let pending = AtomicUsize::new(2);
        let mut gate = ShimSnapshotGate::default();

        let first = gate.try_accept_expected("exec-1", &pending);
        let duplicate = gate.try_accept_expected("exec-1", &pending);

        let _ = writeln!(
            log.file,
            "first={first:?} duplicate={duplicate:?} pending={}",
            pending.load(std::sync::atomic::Ordering::SeqCst)
        );
        assert_eq!(
            first,
            ShimSnapshotGateDecision::Accepted {
                pending_remaining: 1
            }
        );
        assert_eq!(
            duplicate,
            ShimSnapshotGateDecision::RejectedAlreadySnapshotted
        );
        assert_eq!(pending.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn expected_tool_snapshot_queue_provides_stable_tool_result_label() {
        let mut log =
            TestLog::new("expected_tool_snapshot_queue_provides_stable_tool_result_label");
        let queue = Arc::new(Mutex::new(VecDeque::<ExpectedToolSnapshot>::new()));

        push_expected_tool_snapshot(&queue, "exec_command", "codex-write-test", 17);
        let expected =
            pop_expected_tool_snapshot(&queue).expect("expected queued tool snapshot metadata");
        let execution_id =
            tool_result_snapshot_execution_id(&expected.tool_name, &expected.tool_use_id);

        let _ = writeln!(
            log.file,
            "expected={expected:?} execution_id={execution_id}"
        );

        assert_eq!(execution_id, "tool-result-exec_command:codex-write-test");
        assert_eq!(expected.event_index, 17);
        assert!(pop_expected_tool_snapshot(&queue).is_none());
    }

    #[test]
    fn command_trace_shim_scan_ignores_non_library_artifacts() {
        let mut log = TestLog::new("command_trace_shim_scan_ignores_non_library_artifacts");
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("libah_command_trace_shim.rmeta"), "").expect("write rmeta");
        std::fs::write(dir.path().join("libah_command_trace_shim.d"), "").expect("write depfile");
        let lib_name = if cfg!(target_os = "macos") {
            "libah_command_trace_shim-test.dylib"
        } else {
            "libah_command_trace_shim-test.so"
        };
        let lib_path = dir.path().join(lib_name);
        std::fs::write(&lib_path, "").expect("write shim library");

        let found = scan_dir_for_shim_lib(dir.path()).expect("find shim library");
        let _ = writeln!(log.file, "found={}", found.display());
        assert_eq!(found, lib_path);
    }

    #[test]
    fn direct_child_tracker_disambiguates_reused_zero_execution_id() {
        let mut log = TestLog::new("direct_child_tracker_disambiguates_reused_zero_execution_id");
        let mut tracker = AgentCommandTracker::default();

        let first = tracker.track_start("0".to_string(), 1001);
        let duplicate = tracker.track_start("0".to_string(), 1001);
        let second = tracker.track_start("0".to_string(), 1002);
        let first_end = tracker.pop_end("0");
        let delayed_duplicate = tracker.track_start("0".to_string(), 1001);
        let second_end = tracker.pop_end("0");
        let empty = tracker.pop_end("0");

        let _ = writeln!(
            log.file,
            "first={first:?} duplicate={duplicate:?} second={second:?} \
             first_end={first_end:?} delayed_duplicate={delayed_duplicate:?} \
             second_end={second_end:?} empty={empty:?}"
        );
        assert_eq!(first.as_deref(), Some("0:pid:1001"));
        assert!(duplicate.is_none());
        assert_eq!(second.as_deref(), Some("0:pid:1002"));
        assert_eq!(first_end.as_deref(), Some("0:pid:1001"));
        assert!(delayed_duplicate.is_none());
        assert_eq!(second_end.as_deref(), Some("0:pid:1002"));
        assert!(empty.is_none());
    }

    /// With the shim naming each process in its execution id, an end pops
    /// the start of the process that ended — not the oldest direct child —
    /// so a grandchild's (or another child's) end never triggers a direct
    /// child's snapshot early.
    #[test]
    fn direct_child_tracker_pairs_ends_with_the_process_they_name() {
        let mut log = TestLog::new("direct_child_tracker_pairs_ends_with_the_process_they_name");
        let mut tracker = AgentCommandTracker::default();

        let first = tracker.track_start("3001".to_string(), 3001);
        let second = tracker.track_start("3002".to_string(), 3002);
        let unrelated_end = tracker.pop_end("4444");
        let second_end = tracker.pop_end("3002");
        let first_end = tracker.pop_end("3001");
        let duplicate_end = tracker.pop_end("3001");

        let _ = writeln!(
            log.file,
            "first={first:?} second={second:?} unrelated_end={unrelated_end:?} \
             second_end={second_end:?} first_end={first_end:?} duplicate_end={duplicate_end:?}"
        );
        assert_eq!(first.as_deref(), Some("3001:pid:3001"));
        assert!(
            unrelated_end.is_none(),
            "an untracked process's end pops nothing"
        );
        assert_eq!(second_end.as_deref(), Some("3002:pid:3002"));
        assert_eq!(first_end.as_deref(), Some("3001:pid:3001"));
        assert!(
            duplicate_end.is_none(),
            "the second end of a process (exit hook and parent's wait) pops nothing"
        );
    }

    #[test]
    fn gate_accepts_reused_protocol_ids_when_tracker_provides_process_keys() {
        let mut log =
            TestLog::new("gate_accepts_reused_protocol_ids_when_tracker_provides_process_keys");
        let pending = AtomicUsize::new(2);
        let mut tracker = AgentCommandTracker::default();
        let mut gate = ShimSnapshotGate::default();

        tracker.track_start("0".to_string(), 2001);
        tracker.track_start("0".to_string(), 2002);
        let first_key = tracker.pop_end("0").expect("first direct child key");
        let second_key = tracker.pop_end("0").expect("second direct child key");
        let first = gate.try_accept_expected(&first_key, &pending);
        let second = gate.try_accept_expected(&second_key, &pending);

        let _ = writeln!(
            log.file,
            "first_key={first_key} second_key={second_key} first={first:?} second={second:?} pending={}",
            pending.load(std::sync::atomic::Ordering::SeqCst)
        );
        assert_eq!(
            first,
            ShimSnapshotGateDecision::Accepted {
                pending_remaining: 1
            }
        );
        assert_eq!(
            second,
            ShimSnapshotGateDecision::Accepted {
                pending_remaining: 0
            }
        );
        assert_eq!(pending.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn copilot_native_file_tool_markers_accept_colored_rows() {
        let mut log = TestLog::new("copilot_native_file_tool_markers_accept_colored_rows");
        let data =
            b"\x1b[32m\xE2\x97\x8F\x1b[39m \x1b[1mCreate \x1b[22mtest.txt \x1b[32m+1\x1b[39m\r\n\r\n";

        let mut detector = CopilotNativeFileToolMarkerDetector::default();
        let markers = detector.observe(data);

        let _ = writeln!(log.file, "markers={markers:?}");
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].end, data.len() - 2);
        assert_eq!(markers[0].line, "● Create test.txt +1");
    }

    #[test]
    fn copilot_native_file_tool_markers_reject_assistant_rows() {
        let mut log = TestLog::new("copilot_native_file_tool_markers_reject_assistant_rows");
        let data = b"\x1b[35m\xE2\x97\x8F\x1b[39m Done. Created test.txt.\r\n\r\n";

        let mut detector = CopilotNativeFileToolMarkerDetector::default();
        let markers = detector.observe(data);

        let _ = writeln!(log.file, "markers={markers:?}");
        assert!(markers.is_empty());
    }

    #[test]
    fn copilot_native_file_tool_marker_detector_handles_split_rows() {
        let mut log = TestLog::new("copilot_native_file_tool_marker_detector_handles_split_rows");
        let mut detector = CopilotNativeFileToolMarkerDetector::default();

        assert!(detector.observe(b"\x1b[32m\xE2\x97\x8F\x1b[39m Create te").is_empty());
        let second = b"st.txt +1\r\n\r\n\xE2\x97\x8F Done.\r\n";
        let markers = detector.observe(second);

        let _ = writeln!(log.file, "markers={markers:?}");
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].end, b"st.txt +1\r\n".len());
        assert_eq!(markers[0].line, "● Create test.txt +1");
    }

    #[test]
    fn copilot_native_file_tool_marker_detector_accepts_nested_detail_rows() {
        let mut log =
            TestLog::new("copilot_native_file_tool_marker_detector_accepts_nested_detail_rows");
        let data = "● Edit \r\n  └ Create test.txt\r\n\r\n".as_bytes();

        let mut detector = CopilotNativeFileToolMarkerDetector::default();
        let markers = detector.observe(data);

        let _ = writeln!(log.file, "markers={markers:?}");
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].end, "● Edit \r\n  └ Create test.txt\r\n".len());
        assert_eq!(markers[0].line, "└ Create test.txt");
    }

    #[test]
    fn copilot_terminal_markers_match_expected_file_action() {
        let write_expected = ExpectedToolSnapshot {
            tool_name: "apply_patch".to_string(),
            tool_use_id: "copilot-write-test".to_string(),
            event_index: 0,
        };
        let edit_expected = ExpectedToolSnapshot {
            tool_name: "apply_patch".to_string(),
            tool_use_id: "copilot-edit-test".to_string(),
            event_index: 0,
        };

        assert!(terminal_marker_matches_expected_tool_snapshot(
            TerminalToolMarkerKind::CopilotNativeFileTool,
            "└ Create test.txt",
            &write_expected,
        ));
        assert!(!terminal_marker_matches_expected_tool_snapshot(
            TerminalToolMarkerKind::CopilotNativeFileTool,
            "└ Create test.txt",
            &edit_expected,
        ));
        assert!(terminal_marker_matches_expected_tool_snapshot(
            TerminalToolMarkerKind::CopilotNativeFileTool,
            "└ Edit test.txt",
            &edit_expected,
        ));
        assert!(should_defer_tool_result_to_copilot_terminal_marker(
            "apply_patch",
            "copilot-write-test",
        ));
        assert!(should_defer_tool_result_to_copilot_terminal_marker(
            "apply_patch",
            "copilot-edit-test",
        ));
        assert!(!should_defer_tool_result_to_copilot_terminal_marker(
            "apply_patch",
            "call_opaque",
        ));
    }

    #[test]
    fn goose_terminal_markers_match_the_queued_tool_name() {
        let mut log = TestLog::new("goose_terminal_markers_match_the_queued_tool_name");
        let shell_expected = ExpectedToolSnapshot {
            tool_name: "developer__shell".to_string(),
            tool_use_id: "goose-shell-test".to_string(),
            event_index: 0,
        };
        let text_editor_expected = ExpectedToolSnapshot {
            tool_name: "developer__text_editor".to_string(),
            tool_use_id: "goose-text-editor-test".to_string(),
            event_index: 1,
        };

        assert!(terminal_marker_matches_expected_tool_snapshot(
            TerminalToolMarkerKind::GooseDeveloperToolBlock,
            "▸ shell developer",
            &shell_expected,
        ));
        assert!(terminal_marker_matches_expected_tool_snapshot(
            TerminalToolMarkerKind::GooseDeveloperToolBlock,
            "─── shell | developer ──────────────────────────",
            &shell_expected,
        ));
        assert!(terminal_marker_matches_expected_tool_snapshot(
            TerminalToolMarkerKind::GooseDeveloperToolBlock,
            "─── text_editor | developer ───────────────────",
            &text_editor_expected,
        ));
        assert!(!terminal_marker_matches_expected_tool_snapshot(
            TerminalToolMarkerKind::GooseDeveloperToolBlock,
            "▸ edit developer",
            &shell_expected,
        ));

        // goose 1.50.1 renders the header without the extension label, and may
        // announce the expected tool either qualified or bare depending on
        // whether the name was reconciled against the live catalog. Every
        // combination of the two has to agree on the tool, and still has to
        // reject a different tool.
        let bare_shell_expected = ExpectedToolSnapshot {
            tool_name: "shell".to_string(),
            tool_use_id: "goose-shell-test".to_string(),
            event_index: 0,
        };
        for expected in [&shell_expected, &bare_shell_expected] {
            assert!(terminal_marker_matches_expected_tool_snapshot(
                TerminalToolMarkerKind::GooseDeveloperToolBlock,
                "▸ shell",
                expected,
            ));
            assert!(!terminal_marker_matches_expected_tool_snapshot(
                TerminalToolMarkerKind::GooseDeveloperToolBlock,
                "▸ edit",
                expected,
            ));
        }

        let queue = Arc::new(Mutex::new(VecDeque::from([shell_expected])));
        let mismatch = terminal_marker_expected_mismatch_reason(
            &queue,
            TerminalToolMarkerKind::GooseDeveloperToolBlock,
            "▸ edit developer",
        );
        let queued_after_mismatch = queue.lock().expect("lock queue").len();
        let _ = writeln!(
            log.file,
            "mismatch={mismatch:?} queued_after_mismatch={queued_after_mismatch}"
        );
        assert_eq!(
            mismatch.as_deref(),
            Some("mismatched_expected tool=developer__shell id=goose-shell-test")
        );
        assert_eq!(queued_after_mismatch, 1);
    }

    #[test]
    fn codex_rendered_tool_block_detector_waits_for_following_segment_boundary() {
        let mut log =
            TestLog::new("codex_rendered_tool_block_detector_waits_for_following_segment_boundary");
        let mut state = TerminalState::new_with_scrollback(8, 100, 100);
        let mut detector = CodexRenderedToolBlockDetector::default();

        state.process_data("• Explored\r\n".as_bytes());
        assert!(
            detector.observe(&state).is_empty(),
            "a completed Codex row is not a stable boundary until a later segment appears"
        );

        state.process_data("  └ test.txt\r\n\r\n• Added test.txt\r\n".as_bytes());
        let first_blocks = detector.observe(&state);
        let duplicate_blocks = detector.observe(&state);
        detector.mark_emitted(first_blocks.len());
        let emitted_blocks = detector.observe(&state);

        state.process_data("\r\n• Done\r\n".as_bytes());
        let second_blocks = detector.observe(&state);

        let _ = writeln!(
            log.file,
            "first_blocks={first_blocks:?}, duplicate_blocks={duplicate_blocks:?}, emitted_blocks={emitted_blocks:?}, second_blocks={second_blocks:?}"
        );
        assert_eq!(first_blocks.len(), 1);
        assert_eq!(first_blocks[0].ordinal, 1);
        assert_eq!(first_blocks[0].marker_line, "• Explored");
        assert_eq!(duplicate_blocks, first_blocks);
        assert!(emitted_blocks.is_empty());
        assert_eq!(second_blocks.len(), 1);
        assert_eq!(second_blocks[0].ordinal, 2);
        assert_eq!(second_blocks[0].marker_line, "• Added test.txt");
    }

    #[test]
    fn gemini_rendered_tool_block_detector_waits_for_block_terminator() {
        let mut log =
            TestLog::new("gemini_rendered_tool_block_detector_waits_for_block_terminator");
        let mut state = TerminalState::new_with_scrollback(8, 100, 100);
        let detector = GeminiRenderedToolBlockDetector::default();

        // A completed `✓ WriteFile` row is not a stable boundary until its box
        // bottom-border (or the next completed tool operation) renders below it.
        // The diff body alone is not a terminator.
        state.process_data("\u{2713} WriteFile Writing to strings.rs\r\n".as_bytes());
        state.process_data("  \u{2502} + hello\r\n".as_bytes());
        assert!(
            detector.observe(&state).is_empty(),
            "a completed Gemini row is not a stable boundary until its block terminator appears"
        );

        // The box bottom-border closes the block → the row becomes reportable.
        state.process_data("  \u{2570}\u{2500}\u{2500}\u{256F}\r\n".as_bytes());
        let blocks = detector.observe(&state);
        let duplicate_blocks = detector.observe(&state);

        let _ = writeln!(
            log.file,
            "blocks={blocks:?}, duplicate_blocks={duplicate_blocks:?}"
        );
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].ordinal, 1);
        assert!(blocks[0].marker_line.contains("WriteFile"));
        assert_eq!(duplicate_blocks, blocks);
    }

    #[test]
    fn gemini_rendered_tool_block_detector_reports_blocks_across_read_only_rows() {
        let mut log = TestLog::new(
            "gemini_rendered_tool_block_detector_reports_blocks_across_read_only_rows",
        );
        let mut state = TerminalState::new_with_scrollback(8, 100, 100);
        let mut detector = GeminiRenderedToolBlockDetector::default();

        // A read-only `✓ ReadFile` row precedes the awaited write. Its terminator
        // here is the *next* completed tool operation (`✓ WriteFile`), which in
        // turn is closed by its own bottom-border.
        state.process_data("\u{2713} ReadFile config.toml\r\n".as_bytes());
        state.process_data("\u{2713} WriteFile Writing to strings.rs\r\n".as_bytes());
        state.process_data("  \u{2570}\u{2500}\u{2500}\u{256F}\r\n".as_bytes());

        let blocks = detector.observe(&state);
        let _ = writeln!(log.file, "blocks={blocks:?}");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].ordinal, 1);
        assert!(blocks[0].marker_line.contains("ReadFile"));
        assert_eq!(blocks[1].ordinal, 2);
        assert!(blocks[1].marker_line.contains("WriteFile"));

        // The write block's marker matches the `write_file` protocol tool name
        // (canonical mapping), while the read-only row does not — this is what
        // gates the deferred snapshot to the correct `✓ WriteFile` marker.
        assert!(
            TerminalState::completed_gemini_tui_tool_marker_matches_tool_name(
                &blocks[1].marker_line,
                "write_file"
            )
        );
        assert!(
            !TerminalState::completed_gemini_tui_tool_marker_matches_tool_name(
                &blocks[0].marker_line,
                "write_file"
            )
        );

        // Consuming the reported blocks suppresses re-emission until a new
        // completed tool operation renders.
        detector.mark_emitted(blocks.len());
        assert!(detector.observe(&state).is_empty());
    }

    #[test]
    fn goose_rendered_tool_block_marker_reads_cursor_addressed_state() {
        let mut log = TestLog::new("goose_rendered_tool_block_marker_reads_cursor_addressed_state");
        let mut state = TerminalState::new_with_scrollback(8, 100, 100);
        let mut frame = Vec::new();
        frame.extend_from_slice(b"\x1b[?2026h");
        frame.extend_from_slice(
            "\x1b[1;1H─── shell | developer ──────────────────────────".as_bytes(),
        );
        frame.extend_from_slice(
            "\x1b[2;1Hcommand: printf \"%s\\n\" \"hello\" > test.txt".as_bytes(),
        );
        frame.extend_from_slice(b"\x1b[3;1H");
        frame.extend_from_slice(b"\x1b[?2026l");
        state.process_data(&frame);

        let mut detector = GooseRenderedToolBlockDetector::default();
        let blocks = detector.observe(&state);
        let duplicate_blocks = detector.observe(&state);

        let _ = writeln!(
            log.file,
            "blocks={blocks:?}, duplicate_blocks={duplicate_blocks:?}"
        );
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].ordinal, 1);
        assert!(blocks[0].header_line.starts_with("─── shell | developer"));
        assert!(duplicate_blocks.is_empty());
    }

    #[test]
    fn goose_rendered_tool_block_marker_requires_detail_before_separator() {
        let mut log =
            TestLog::new("goose_rendered_tool_block_marker_requires_detail_before_separator");
        let mut state = TerminalState::new_with_scrollback(8, 100, 100);
        state.process_data("─── shell | developer ──────────────────────────\r\n".as_bytes());
        state.process_data(b"\r\n");

        let mut detector = GooseRenderedToolBlockDetector::default();
        let blocks = detector.observe(&state);

        let _ = writeln!(log.file, "blocks={blocks:?}");
        assert!(blocks.is_empty());
    }
}

#[cfg(test)]
mod display_area_tests {
    use super::compute_display_area_for_pty;
    use std::io::Write;
    use std::time::SystemTime;

    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let mut dir = std::env::temp_dir();
            dir.push("ah_tui_logs");
            std::fs::create_dir_all(&dir).expect("create log directory");

            let timestamp =
                SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
            let file_name = format!(
                "{}_{}_{}.log",
                test_name,
                std::process::id(),
                timestamp.as_nanos()
            );
            dir.push(file_name);
            let file = std::fs::File::create(&dir).expect("create log file");
            Self { file, path: dir }
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    #[test]
    fn display_area_clamps_tiny_terminals_to_non_zero_size() {
        let mut log = TestLog::new("display_area_clamps_tiny_terminals_to_non_zero_size");
        let (cols, rows) = compute_display_area_for_pty(0, 1);
        let _ = writeln!(log.file, "cols={cols}, rows={rows}");
        assert_eq!((cols, rows), (1, 1));
    }

    /// The agent's PTY gets every column of the viewer and every row but the
    /// status bar's: no column is reserved beside its terminal
    /// (`specs/ah-agent-record.md` §3, the retired `--gutter`).
    #[test]
    fn display_area_gives_the_agent_the_viewer_width() {
        let mut log = TestLog::new("display_area_gives_the_agent_the_viewer_width");
        for (outer_cols, outer_rows) in [(120, 40), (5, 45), (1, 2)] {
            let (cols, rows) = compute_display_area_for_pty(outer_cols, outer_rows);
            let _ = writeln!(
                log.file,
                "outer={outer_cols}x{outer_rows} -> cols={cols}, rows={rows}"
            );
            assert_eq!(
                (cols, rows),
                (outer_cols, outer_rows - 1),
                "the PTY of a {outer_cols}x{outer_rows} viewer"
            );
        }
    }
}

#[cfg(test)]
mod session_backlog_tests {
    use super::{
        SESSION_SOCKET_MAX_BYTES, SESSION_SOCKET_MAX_FRAMES, SessionSocket, TaskManagerMessage,
    };

    /// The follower socket's retained frames respect both the frame count
    /// and the byte size limits it is created with.
    #[test]
    fn backlog_capped_by_frames_and_bytes() {
        let socket = SessionSocket::new(80, 24);
        for _ in 0..(SESSION_SOCKET_MAX_FRAMES + 50) {
            socket.broadcast(&TaskManagerMessage::PtyData(vec![b'x'; 16]));
        }
        // The first frame a follower is sent is the floor, not a retained frame.
        let (frames, _rx) = socket.subscribe_with_backlog();
        assert!(
            frames.len() - 1 <= SESSION_SOCKET_MAX_FRAMES,
            "frame cap not enforced: {} retained",
            frames.len() - 1
        );

        // Oversized frames force byte-based eviction.
        socket.broadcast(&TaskManagerMessage::PtyData(vec![
            b'x';
            SESSION_SOCKET_MAX_BYTES
        ]));
        socket.broadcast(&TaskManagerMessage::PtyData(vec![
            b'x';
            SESSION_SOCKET_MAX_BYTES
        ]));
        let (frames, _rx) = socket.subscribe_with_backlog();
        let total: usize = frames.iter().skip(1).map(Vec::len).sum();
        assert!(
            total <= SESSION_SOCKET_MAX_BYTES,
            "byte cap not enforced: {total} > {SESSION_SOCKET_MAX_BYTES}"
        );
    }
}

#[cfg(test)]
mod session_socket_tests;

#[cfg(test)]
mod paste_payload_tests;

#[cfg(test)]
mod headless_pane_filter_tests {
    use super::HeadlessPaneFilter;
    use std::io::Write;
    use std::time::SystemTime;

    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let mut dir = std::env::temp_dir();
            dir.push("ah_tui_logs");
            std::fs::create_dir_all(&dir).expect("create log directory");

            let timestamp =
                SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
            let file_name = format!(
                "{}_{}_{}.log",
                test_name,
                std::process::id(),
                timestamp.as_nanos()
            );
            dir.push(file_name);
            let file = std::fs::File::create(&dir).expect("create log file");
            Self { file, path: dir }
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    /// Helper: filter a single chunk and return the output bytes.
    fn filter_one(data: &[u8]) -> Vec<u8> {
        let mut f = HeadlessPaneFilter::new(24, 80);
        let mut out = Vec::new();
        f.filter_chunk(data, &mut out);
        f.flush_pending(&mut out);
        out
    }

    /// Helper: filter across two chunks and return the combined output.
    fn filter_two(chunk1: &[u8], chunk2: &[u8]) -> Vec<u8> {
        let mut f = HeadlessPaneFilter::new(24, 80);
        let mut out = Vec::new();
        f.filter_chunk(chunk1, &mut out);
        f.filter_chunk(chunk2, &mut out);
        f.flush_pending(&mut out);
        out
    }

    #[test]
    fn headless_filter_single_enable() {
        let mut log = TestLog::new("headless_filter_single_enable");
        let result = filter_one(b"\x1b[?1000h");
        let _ = writeln!(log.file, "input=ESC[?1000h, output={:?}", result);
        assert!(result.is_empty(), "X11 mouse enable should be stripped");
    }

    #[test]
    fn headless_filter_single_disable() {
        let mut log = TestLog::new("headless_filter_single_disable");
        let result = filter_one(b"\x1b[?1000l");
        let _ = writeln!(log.file, "input=ESC[?1000l, output={:?}", result);
        assert!(result.is_empty(), "X11 mouse disable should be stripped");
    }

    #[test]
    fn headless_filter_all_mouse_modes() {
        let mut log = TestLog::new("headless_filter_all_mouse_modes");
        // Test each individual mouse mode (enable and disable).
        let modes = [
            (b"\x1b[?9h" as &[u8], "X10 compat enable"),
            (b"\x1b[?9l", "X10 compat disable"),
            (b"\x1b[?1000h", "X11 Normal enable"),
            (b"\x1b[?1000l", "X11 Normal disable"),
            (b"\x1b[?1002h", "Button Event enable"),
            (b"\x1b[?1002l", "Button Event disable"),
            (b"\x1b[?1003h", "Any Event enable"),
            (b"\x1b[?1003l", "Any Event disable"),
            (b"\x1b[?1005h", "UTF-8 Mouse enable"),
            (b"\x1b[?1005l", "UTF-8 Mouse disable"),
            (b"\x1b[?1006h", "SGR Extended enable"),
            (b"\x1b[?1006l", "SGR Extended disable"),
            (b"\x1b[?1015h", "URXVT Extended enable"),
            (b"\x1b[?1015l", "URXVT Extended disable"),
            (b"\x1b[?1016h", "SGR Pixel enable"),
            (b"\x1b[?1016l", "SGR Pixel disable"),
        ];
        for (seq, label) in modes {
            let result = filter_one(seq);
            let _ = writeln!(log.file, "{label}: output={:?}", result);
            assert!(
                result.is_empty(),
                "{label} should be stripped, got {result:?}"
            );
        }
    }

    #[test]
    fn headless_filter_all_alt_screen_modes() {
        let mut log = TestLog::new("headless_filter_all_alt_screen_modes");
        // All alternate screen mode variants should be stripped.
        let modes = [
            (b"\x1b[?47h" as &[u8], "alt screen old enable"),
            (b"\x1b[?47l", "alt screen old disable"),
            (b"\x1b[?1047h", "alt screen clear enable"),
            (b"\x1b[?1047l", "alt screen clear disable"),
            (b"\x1b[?1049h", "alt screen+cursor enable"),
            (b"\x1b[?1049l", "alt screen+cursor disable"),
        ];
        for (seq, label) in modes {
            let result = filter_one(seq);
            let _ = writeln!(log.file, "{label}: output={:?}", result);
            assert!(
                result.is_empty(),
                "{label} should be stripped, got {result:?}"
            );
        }
    }

    #[test]
    fn headless_filter_multiple_in_one_chunk() {
        let mut log = TestLog::new("headless_filter_multiple_in_one_chunk");
        // Multiple stripped sequences concatenated in a single chunk.
        let mut input = Vec::new();
        input.extend_from_slice(b"\x1b[?1000h");
        input.extend_from_slice(b"\x1b[?1006h");
        input.extend_from_slice(b"\x1b[?1003h");
        let result = filter_one(&input);
        let _ = writeln!(log.file, "output={:?}", result);
        assert!(
            result.is_empty(),
            "multiple stripped sequences should all be removed"
        );
    }

    #[test]
    fn headless_filter_combined_form_all_stripped() {
        let mut log = TestLog::new("headless_filter_combined_form_all_stripped");
        // Combined form: \x1b[?1000;1006h — both are stripped modes.
        let result = filter_one(b"\x1b[?1000;1006h");
        let _ = writeln!(log.file, "input=ESC[?1000;1006h, output={:?}", result);
        assert!(
            result.is_empty(),
            "combined all-stripped form should be discarded entirely"
        );
    }

    #[test]
    fn headless_filter_combined_form_mixed() {
        let mut log = TestLog::new("headless_filter_combined_form_mixed");
        // Combined form: \x1b[?1000;25h — 1000 is stripped, 25 is cursor show.
        let result = filter_one(b"\x1b[?1000;25h");
        let _ = writeln!(log.file, "input=ESC[?1000;25h, output={:?}", result);
        assert_eq!(
            result, b"\x1b[?25h",
            "mixed form should keep non-stripped modes"
        );
    }

    #[test]
    fn headless_filter_combined_form_mixed_multiple() {
        let mut log = TestLog::new("headless_filter_combined_form_mixed_multiple");
        // \x1b[?25;1000;7;1006l — stripped modes 1000/1006 removed, 25/7 kept.
        let result = filter_one(b"\x1b[?25;1000;7;1006l");
        let _ = writeln!(log.file, "input=ESC[?25;1000;7;1006l, output={:?}", result);
        assert_eq!(
            result, b"\x1b[?25;7l",
            "mixed form should keep all non-stripped modes in order"
        );
    }

    #[test]
    fn headless_filter_combined_alt_screen_and_mouse_stripped() {
        let mut log = TestLog::new("headless_filter_combined_alt_screen_and_mouse_stripped");
        // Combined form mixing alt screen (1049) and mouse (1000) — both stripped.
        let result = filter_one(b"\x1b[?1049;1000h");
        let _ = writeln!(log.file, "input=ESC[?1049;1000h, output={:?}", result);
        assert!(
            result.is_empty(),
            "combined alt-screen + mouse should be stripped entirely"
        );
    }

    #[test]
    fn headless_filter_combined_alt_screen_mixed() {
        let mut log = TestLog::new("headless_filter_combined_alt_screen_mixed");
        // Combined form: \x1b[?1049;25h — 1049 is stripped, 25 is cursor show.
        let result = filter_one(b"\x1b[?1049;25h");
        let _ = writeln!(log.file, "input=ESC[?1049;25h, output={:?}", result);
        assert_eq!(
            result, b"\x1b[?25h",
            "mixed alt-screen form should keep non-stripped modes"
        );
    }

    #[test]
    fn headless_filter_normal_escapes_pass_through() {
        let mut log = TestLog::new("headless_filter_normal_escapes_pass_through");
        // CSI sequences that are NOT DEC private mode (no '?') should pass through.
        let input = b"\x1b[2J"; // Clear screen
        let result = filter_one(input);
        let _ = writeln!(log.file, "input=ESC[2J, output={:?}", result);
        assert_eq!(
            result,
            input.as_slice(),
            "non-DEC-private CSI should pass through"
        );
    }

    #[test]
    fn headless_filter_dec_private_non_stripped_passes_through() {
        let mut log = TestLog::new("headless_filter_dec_private_non_stripped_passes_through");
        // DEC private modes that are NOT in HEADLESS_STRIPPED_MODES should pass through.
        let input = b"\x1b[?25h"; // Show cursor
        let result = filter_one(input);
        let _ = writeln!(log.file, "input=ESC[?25h, output={:?}", result);
        assert_eq!(
            result,
            input.as_slice(),
            "DEC show cursor should pass through"
        );
    }

    #[test]
    fn headless_filter_non_escape_data_passes_through() {
        let mut log = TestLog::new("headless_filter_non_escape_data_passes_through");
        let input = b"Hello, world!\n";
        let result = filter_one(input);
        let _ = writeln!(log.file, "output_len={}", result.len());
        assert_eq!(
            result,
            input.as_slice(),
            "plain text should pass through unchanged"
        );
    }

    #[test]
    fn headless_filter_interleaved_data() {
        let mut log = TestLog::new("headless_filter_interleaved_data");
        // Normal text, then stripped sequence, then more text.
        let mut input = Vec::new();
        input.extend_from_slice(b"before");
        input.extend_from_slice(b"\x1b[?1003h");
        input.extend_from_slice(b"after");
        let result = filter_one(&input);
        let _ = writeln!(log.file, "output={:?}", String::from_utf8_lossy(&result));
        assert_eq!(
            result, b"beforeafter",
            "only stripped sequence should be removed"
        );
    }

    #[test]
    fn headless_filter_split_across_chunks() {
        let mut log = TestLog::new("headless_filter_split_across_chunks");
        // Split \x1b[?1000h at various boundary points.
        let full = b"\x1b[?1000h";

        for split_at in 1..full.len() {
            let chunk1 = &full[..split_at];
            let chunk2 = &full[split_at..];
            let result = filter_two(chunk1, chunk2);
            let _ = writeln!(
                log.file,
                "split_at={split_at}: chunk1={chunk1:?}, chunk2={chunk2:?}, output={result:?}"
            );
            assert!(
                result.is_empty(),
                "split at {split_at} should still strip: got {result:?}"
            );
        }
    }

    #[test]
    fn headless_filter_split_with_surrounding_data() {
        let mut log = TestLog::new("headless_filter_split_with_surrounding_data");
        // "hello\x1b[?10" in chunk 1, "03hworld" in chunk 2.
        let result = filter_two(b"hello\x1b[?10", b"03hworld");
        let _ = writeln!(log.file, "output={:?}", String::from_utf8_lossy(&result));
        assert_eq!(
            result, b"helloworld",
            "stripped seq split across chunks with surrounding data"
        );
    }

    #[test]
    fn headless_filter_non_csi_escape_passes_through() {
        let mut log = TestLog::new("headless_filter_non_csi_escape_passes_through");
        // ESC followed by something other than '[' — e.g. ESC 'c' (RIS).
        let input = b"\x1bc";
        let result = filter_one(input);
        let _ = writeln!(log.file, "input=ESC c, output={:?}", result);
        assert_eq!(
            result,
            input.as_slice(),
            "non-CSI escape should pass through"
        );
    }

    #[test]
    fn headless_filter_empty_input() {
        let mut log = TestLog::new("headless_filter_empty_input");
        let result = filter_one(b"");
        let _ = writeln!(log.file, "output_len={}", result.len());
        assert!(result.is_empty(), "empty input should produce empty output");
    }

    #[test]
    fn headless_filter_alternate_screen_stripped() {
        let mut log = TestLog::new("headless_filter_alternate_screen_stripped");
        // DEC alternate screen sequences (1049) are now stripped to keep the pane
        // in primary screen for dead-pane scroll and copy-mode scrollback.
        let enable = b"\x1b[?1049h";
        let disable = b"\x1b[?1049l";
        let result_enable = filter_one(enable);
        let result_disable = filter_one(disable);
        let _ = writeln!(
            log.file,
            "enable={:?}, disable={:?}",
            result_enable, result_disable
        );
        assert!(
            result_enable.is_empty(),
            "alt screen enable should be stripped"
        );
        assert!(
            result_disable.is_empty(),
            "alt screen disable should be stripped"
        );
    }

    #[test]
    fn headless_filter_bracketed_paste_passes_through() {
        let mut log = TestLog::new("headless_filter_bracketed_paste_passes_through");
        // Bracketed paste mode (2004) is NOT a stripped mode.
        let enable = b"\x1b[?2004h";
        let disable = b"\x1b[?2004l";
        let result_enable = filter_one(enable);
        let result_disable = filter_one(disable);
        let _ = writeln!(
            log.file,
            "enable={:?}, disable={:?}",
            result_enable, result_disable
        );
        assert_eq!(
            result_enable,
            enable.as_slice(),
            "bracketed paste enable should pass through"
        );
        assert_eq!(
            result_disable,
            disable.as_slice(),
            "bracketed paste disable should pass through"
        );
    }

    #[test]
    fn headless_filter_realistic_agent_startup() {
        let mut log = TestLog::new("headless_filter_realistic_agent_startup");
        // Simulate a realistic sequence: agent enters alt screen, enables mouse modes,
        // shows cursor, then sends some output. Alt screen and mouse are stripped.
        let mut input = Vec::new();
        input.extend_from_slice(b"\x1b[?1049h"); // Enter alt screen (stripped)
        input.extend_from_slice(b"\x1b[?25l"); // Hide cursor (kept)
        input.extend_from_slice(b"\x1b[?1000h"); // X11 mouse (stripped)
        input.extend_from_slice(b"\x1b[?1002h"); // Button event mouse (stripped)
        input.extend_from_slice(b"\x1b[?1003h"); // Any event mouse (stripped)
        input.extend_from_slice(b"\x1b[?1006h"); // SGR extended mouse (stripped)
        input.extend_from_slice(b"Agent output here\r\n");
        input.extend_from_slice(b"\x1b[?25h"); // Show cursor (kept)

        let result = filter_one(&input);
        let _ = writeln!(log.file, "output={:?}", String::from_utf8_lossy(&result));

        // Expected: hide cursor, output, show cursor — no alt screen or mouse seqs.
        let mut expected = Vec::new();
        expected.extend_from_slice(b"\x1b[?25l");
        expected.extend_from_slice(b"Agent output here\r\n");
        expected.extend_from_slice(b"\x1b[?25h");
        assert_eq!(
            result, expected,
            "realistic startup should strip alt screen and mouse sequences"
        );
    }

    /// agy's sign-in interstitial (HL19, `specs/ah-agent-record.md` § 7.2):
    /// a line on the main screen, a switch to the alternate screen, which is
    /// cleared and gets the banner, the leave, and the session drawn from the
    /// cursor the leave restores, clearing only from there down.
    const MAIN_LINE: &[u8] = b"main screen line\r\n";
    const BANNER: &str = "You are currently not signed in.";
    fn agy_like_stream() -> Vec<u8> {
        let mut stream = Vec::new();
        stream.extend_from_slice(MAIN_LINE);
        stream.extend_from_slice(b"\x1b[?1049h\x1b[H\x1b[2J");
        stream.extend_from_slice(b"Welcome to the Antigravity CLI. ");
        stream.extend_from_slice(BANNER.as_bytes());
        stream.extend_from_slice(b"\r\nSigning in...\r\n\r\nSelect login method:\r\n");
        stream.extend_from_slice(b"\x1b[?1049l");
        stream.extend_from_slice(b"session prompt >\x1b[J");
        stream
    }

    /// The pane's visible text after `output` is written to a 24x80 terminal.
    fn pane_after(output: &[u8]) -> String {
        let mut pane = vt100::Parser::new(24, 80, 0);
        pane.process(output);
        pane.screen().contents()
    }

    /// The leave redraws the main screen saved at the switch, in its place in
    /// the stream: the banner is gone from the pane, the main screen's line
    /// is back, and the session lands under it, where the agent drew it. The
    /// switches themselves never reach the pane. Fails with the leave
    /// ignored, as before HL19 (the banner stays above the session).
    #[test]
    fn headless_filter_leave_redraws_the_main_screen() {
        let mut log = TestLog::new("headless_filter_leave_redraws_the_main_screen");
        let output = filter_one(&agy_like_stream());
        let pane = pane_after(&output);
        let _ = writeln!(
            log.file,
            "output={:?}\npane:\n{pane}",
            String::from_utf8_lossy(&output)
        );
        assert!(
            !pane.contains(BANNER),
            "the banner is not on the pane:\n{pane}"
        );
        assert!(
            !pane.contains("Select login method"),
            "nor the menu:\n{pane}"
        );
        assert_eq!(
            pane.lines().take(2).collect::<Vec<_>>(),
            ["main screen line", "session prompt >"],
            "the main screen is back, the session under it:\n{pane}"
        );
        assert!(
            !output.windows(5).any(|w| w == b"\x1b[?10" || w == b"\x1b[?47"),
            "no alternate-screen switch reaches the pane: {:?}",
            String::from_utf8_lossy(&output)
        );
    }

    /// The same stream, split at every byte: the switches are recognised
    /// across chunk boundaries and the pane model is fed in order.
    #[test]
    fn headless_filter_leave_redraws_across_chunk_boundaries() {
        let mut log = TestLog::new("headless_filter_leave_redraws_across_chunks");
        let stream = agy_like_stream();
        let mut f = HeadlessPaneFilter::new(24, 80);
        let mut output = Vec::new();
        for byte in &stream {
            f.filter_chunk(std::slice::from_ref(byte), &mut output);
        }
        f.flush_pending(&mut output);
        let pane = pane_after(&output);
        let _ = writeln!(log.file, "pane:\n{pane}");
        assert_eq!(
            pane,
            pane_after(&filter_one(&stream)),
            "chunking changes nothing"
        );
        assert!(
            !pane.contains(BANNER),
            "the banner is not on the pane:\n{pane}"
        );
    }

    /// A switch combined with mouse modes (`CSI ? 1049 ; 1006 h`) and with a
    /// mode that is kept (`CSI ? 1049 ; 2004 l`) is emulated too; a second
    /// switch before the leave keeps the first saved screen, and a leave
    /// without a switch writes nothing.
    #[test]
    fn headless_filter_emulates_combined_and_repeated_switches() {
        let mut log = TestLog::new("headless_filter_emulates_combined_switches");
        let mut stream = Vec::new();
        stream.extend_from_slice(MAIN_LINE);
        stream.extend_from_slice(b"\x1b[?1049;1006h\x1b[H\x1b[2J");
        stream.extend_from_slice(BANNER.as_bytes());
        stream.extend_from_slice(b"\x1b[?47h");
        stream.extend_from_slice(b"\x1b[?1049;2004l");
        let output = filter_one(&stream);
        let pane = pane_after(&output);
        let _ = writeln!(
            log.file,
            "output={:?}\npane:\n{pane}",
            String::from_utf8_lossy(&output)
        );
        assert!(
            !pane.contains(BANNER),
            "the banner is not on the pane:\n{pane}"
        );
        assert!(
            pane.starts_with("main screen line"),
            "the first saved screen:\n{pane}"
        );
        assert!(
            output.windows(8).any(|w| w == b"\x1b[?2004l"),
            "the kept mode still reaches the pane: {:?}",
            String::from_utf8_lossy(&output)
        );
        assert!(
            filter_one(b"\x1b[?1049l").is_empty(),
            "a leave without a switch"
        );
    }

    /// The pane model follows a resize: a main screen of the new size is
    /// redrawn whole (a line below the old last row survives the leave).
    #[test]
    fn headless_filter_redraw_follows_a_resize() {
        let mut log = TestLog::new("headless_filter_redraw_follows_a_resize");
        let mut f = HeadlessPaneFilter::new(5, 40);
        f.resize(10, 40);
        let mut stream = Vec::new();
        stream.extend_from_slice(b"\x1b[9;1Hrow nine");
        stream.extend_from_slice(b"\x1b[?1049h\x1b[H\x1b[2J");
        stream.extend_from_slice(BANNER.as_bytes());
        stream.extend_from_slice(b"\x1b[?1049l");
        let mut output = Vec::new();
        f.filter_chunk(&stream, &mut output);
        let mut pane = vt100::Parser::new(10, 40, 0);
        pane.process(&output);
        let text = pane.screen().contents();
        let _ = writeln!(log.file, "pane:\n{text}");
        assert!(
            text.contains("row nine"),
            "the resized main screen is redrawn:\n{text}"
        );
        assert!(
            !text.contains(BANNER),
            "the banner is not on the pane:\n{text}"
        );
    }

    /// One 20x6 main screen of the cases where the vt100 fork follows tmux
    /// and upstream vt100 does not (`specs/ah-agent-record.md` § 7.2, "Where
    /// the parser follows xterm"): a cursor up after a last-column character,
    /// a character with VS16, an emoji ZWJ sequence and an IND.
    const FORK_CASES: &str = "\x1b[2;1Habcdefghijklmnopqrst\x1b[AX\
        \x1b[3;1H\u{26a0}\u{fe0f}Y\
        \x1b[4;1H\u{2764}\u{fe0f}\u{200d}\u{1f525}W\
        \x1b[5;1Hp\x1bDq";

    /// The cells tmux 3.6a lays [`FORK_CASES`] out in, as (row, column,
    /// contents, two columns wide), measured in a detached 20x6 session
    /// written with `stty -opost`; its cursor ends at row 5, column 2.
    fn tmux_layout_of_fork_cases() -> Vec<(u16, u16, String, bool)> {
        let mut cells = vec![(0, 19, "X".to_string(), false)];
        cells.extend(('a'..='t').zip(0..).map(|(c, col)| (1, col, c.to_string(), false)));
        cells.extend([
            (2, 0, "\u{26a0}\u{fe0f}".to_string(), true),
            (2, 2, "Y".to_string(), false),
            (3, 0, "\u{2764}\u{fe0f}\u{200d}\u{1f525}".to_string(), true),
            (3, 2, "W".to_string(), false),
            (4, 0, "p".to_string(), false),
            (5, 1, "q".to_string(), false),
        ]);
        cells
    }

    /// The headless mirror redraws the main screen it saved at a switch to
    /// the alternate screen, from its own model of the pane, as tmux showed
    /// it before the switch: the model is the fork's parser, with no filter
    /// of its own. The pane is stood in for by a 20x6 vt100 screen fed the
    /// mirror's whole output; the redraw positions every row and the cursor
    /// absolutely, so what it shows after the leave is the redraw (fed to
    /// tmux, the redraw gives the same layout). Fails with the fork at
    /// 2a2fc6a: X wraps onto row 1, the VS16 character and the heart are
    /// narrow cells, and `q` is printed on `p`'s row.
    #[test]
    fn headless_filter_redraws_the_main_screen_as_tmux_laid_it_out() {
        let mut log = TestLog::new("headless_filter_redraws_the_main_screen_as_tmux_laid_it_out");
        let mut f = HeadlessPaneFilter::new(6, 20);
        let mut stream = FORK_CASES.as_bytes().to_vec();
        stream.extend_from_slice(b"\x1b[?1049h\x1b[H\x1b[2J");
        stream.extend_from_slice(BANNER.as_bytes());
        stream.extend_from_slice(b"\x1b[?1049l");
        let mut output = Vec::new();
        f.filter_chunk(&stream, &mut output);
        let _ = writeln!(log.file, "output={:?}", String::from_utf8_lossy(&output));
        let mut pane = vt100::Parser::new(6, 20, 0);
        pane.process(&output);
        let screen = pane.screen();
        let mut cells = Vec::new();
        for row in 0..6 {
            for col in 0..20 {
                if let Some(cell) = screen.cell(row, col).filter(|cell| cell.has_contents()) {
                    cells.push((row, col, cell.contents().to_string(), cell.is_wide()));
                }
            }
        }
        assert_eq!(
            cells,
            tmux_layout_of_fork_cases(),
            "the pane's cells after the leave, as (row, column, contents, wide)"
        );
        assert_eq!(screen.cursor_position(), (5, 2), "the pane's cursor");
    }

    /// The restore the headless teardown writes on a pane.
    const PANE_RESTORE: &[u8] = b"\x1b[?1049l\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[r";

    /// An agent's output that draws two full-screen frames, and the recorded
    /// terminal state it leaves, which has frame scrollback to dump. Frame lines
    /// count toward the scrollback cap, so the cap must leave room for them.
    fn framed_agent() -> (&'static [u8], ah_recorder::TerminalState) {
        let output: &[u8] = b"\x1b[?1049h\x1b[HFRAME-ONE\r\n\x1b[HFRAME-TWO\x1b[?1049lANSWER\r\n";
        let mut state = ah_recorder::TerminalState::new_with_scrollback(5, 40, 100);
        state.process_data(output);
        assert!(
            state.frame_scrollback_line_count() > 0,
            "the stand-in output draws frames"
        );
        (output, state)
    }

    /// The overlay key toggles the headless overlay only when stdout is a
    /// terminal; on a pipe or a file it is the agent's key like any other
    /// (`specs/ah-agent-record.md` § 7.2). Other keys are never the toggle.
    #[test]
    fn headless_overlay_key_toggles_only_on_a_terminal_stdout() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut log = TestLog::new("headless_overlay_key_toggles_only_on_a_terminal_stdout");
        let f2 = KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE);
        let f3 = KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE);
        let x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        // (key, overlay key, stdout is a terminal, toggles)
        let rows = [
            (f2, 2, true, true),
            (f2, 2, false, false),
            (f3, 3, true, true),
            (f3, 2, true, false),
            (x, 2, true, false),
            (x, 2, false, false),
        ];
        for (key, overlay_key, stdout_is_terminal, toggles) in rows {
            let got = super::is_headless_overlay_toggle(&key, overlay_key, stdout_is_terminal);
            let _ = writeln!(
                log.file,
                "key={:?} overlay_key={overlay_key} stdout_is_terminal={stdout_is_terminal} \
                 toggles={got}",
                key.code
            );
            assert_eq!(
                got, toggles,
                "{:?} with --overlay-key {overlay_key}, stdout a terminal: {stdout_is_terminal}",
                key.code
            );
        }
    }

    /// A stdout that is not a terminal (a pipe or a file, a one-shot launch's
    /// result) gets the agent's bytes unchanged, and nothing at the end: no
    /// restore of a pane's modes, no frame dump
    /// (`specs/CLI/direct-launchers.md` § "One-shot launches end after the
    /// answer"). Fails with the mirror filtering, or the teardown writing,
    /// regardless of what stdout is.
    #[test]
    fn headless_mirror_off_a_terminal_writes_only_the_agents_bytes() {
        let mut log = TestLog::new("headless_mirror_off_a_terminal_writes_only_the_agents_bytes");
        let (agent_output, state) = framed_agent();
        let mut mirror = super::HeadlessMirror::new(false, 5, 40);
        let mut out = Vec::new();
        for chunk in agent_output.chunks(7) {
            mirror.mirror_chunk(chunk, &mut out);
        }
        mirror.write_teardown(&mut out, &state);
        let _ = writeln!(log.file, "output={:?}", String::from_utf8_lossy(&out));
        assert_eq!(
            out,
            agent_output,
            "stdout holds exactly the agent's bytes; got {:?}",
            String::from_utf8_lossy(&out)
        );
    }

    /// On a terminal (a tmux pane) the mirror still filters for the pane and
    /// the teardown still restores the pane's modes and dumps the frames.
    #[test]
    fn headless_mirror_on_a_terminal_restores_the_pane_and_dumps_frames() {
        let mut log =
            TestLog::new("headless_mirror_on_a_terminal_restores_the_pane_and_dumps_frames");
        let (agent_output, state) = framed_agent();
        let mut mirror = super::HeadlessMirror::new(true, 5, 40);
        let mut mirrored = Vec::new();
        mirror.mirror_chunk(agent_output, &mut mirrored);
        let mut teardown = Vec::new();
        mirror.write_teardown(&mut teardown, &state);
        let _ = writeln!(
            log.file,
            "mirrored={:?}\nteardown={:?}",
            String::from_utf8_lossy(&mirrored),
            String::from_utf8_lossy(&teardown)
        );
        assert!(
            !mirrored.windows(8).any(|w| w == b"\x1b[?1049h"),
            "the pane's mirror strips the alternate-screen switch"
        );
        assert!(
            teardown.starts_with(PANE_RESTORE),
            "the teardown restores the pane's modes first"
        );
        let dump = String::from_utf8_lossy(&teardown[PANE_RESTORE.len()..]).into_owned();
        assert!(
            dump.contains("FRAME-ONE"),
            "the teardown dumps the captured frames: {dump:?}"
        );
    }
}

#[cfg(test)]
mod passthrough_session_event_forwarder_tests {
    use super::{PassthroughSessionEventForwarder, TaskManagerMessage};
    use ah_core::task_manager_ipc::IpcListener;
    use ah_rest_api_contract::{SessionEvent, SessionLogLevel};
    use std::io::Write as _;

    #[tokio::test]
    async fn direct_passthrough_forwarder_delivers_proven_native_event_to_rest_socket()
    -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let socket_path = temp.path().join("task-manager.sock");
        let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/passthrough-session-event-forwarder");
        std::fs::create_dir_all(&log_dir)?;
        let log_path = log_dir.join(format!(
            "direct-forwarder-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let mut log = std::fs::File::create(&log_path)?;
        let mut listener = IpcListener::bind(&socket_path)?;
        let session_id = "isolation-session";
        let sentinel = "PROVEN_NATIVE_EVENT";

        let forwarder = PassthroughSessionEventForwarder::start_with_mode(
            socket_path.to_str().expect("UTF-8 test socket path"),
            session_id,
            true,
            None,
            None,
        )
        .await?;
        let mut stream = listener.accept().await?;
        let event = SessionEvent::log(SessionLogLevel::Info, sentinel.to_string(), None, 42);
        assert_eq!(
            forwarder.sender.max_capacity(),
            super::PASSTHROUGH_EVENT_FORWARDER_CAPACITY,
            "structured event forwarding must remain bounded"
        );
        forwarder.send(event.clone(), "test native event").await;

        let registration = TaskManagerMessage::read_from(&mut stream).await?;
        let received = TaskManagerMessage::read_from(&mut stream).await?;
        writeln!(log, "registration={registration:?} event={received:?}")?;

        assert!(
            matches!(
                registration,
                TaskManagerMessage::RegisterRunner(ref payload)
                    if payload.session_id == session_id.as_bytes()
                        && payload.runner_protocol_version
                            == ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT
            ),
            "direct event-only connections must not claim recorder-control ownership; log={}",
            log_path.display()
        );
        assert_eq!(
            received,
            TaskManagerMessage::SessionEvent(event),
            "the recorder-proven native event must reach the REST event stream; log={}",
            log_path.display()
        );
        forwarder.finish().await;
        Ok(())
    }
}

#[cfg(test)]
mod daemon_session_client_migration_tests;

#[cfg(test)]
mod hand_over_recording_tests;

#[cfg(test)]
mod fm1_recorder_fusion_tests {
    //! FM1: prove the recorder feeds native session-file events into its
    //! EventFusionBuffer so the AHR carries real tool/thought RecAgentEvents.
    use super::{FusionConfig, HashMap, feed_session_file_event_into_fusion};
    // Only used by the `#[cfg(unix)]` passthrough-recorder test below, which
    // spawns `/bin/sh` as the recorded child.
    #[cfg(unix)]
    use super::{
        SecretShieldingPosture, fusion_feed_from_session_file_event,
        monitoring_capabilities_session_event,
    };
    use ah_agents::{CodexSessionWatcher, SessionFileWatcher};
    use ah_recorder::{AhrEvent, AhrReader, AhrWriter, PtyEvent, RecordingSession, WriterConfig};
    use ah_rest_api_contract::types::SessionEvent;
    use std::time::Duration;

    #[derive(Debug)]
    pub(super) struct NoopChildKiller;
    impl portable_pty::ChildKiller for NoopChildKiller {
        fn kill(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(NoopChildKiller)
        }
    }

    pub(super) async fn drain_codex_events(
        path: std::path::PathBuf,
    ) -> Vec<ah_agents::SessionFileEvent> {
        let mut watcher = CodexSessionWatcher::new(path);
        let mut rx = watcher.start(false).await.expect("start codex watcher");
        let mut events = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_millis(1500), rx.recv()).await {
                Ok(Some(ev)) => events.push(ev),
                Ok(None) => break,
                Err(_) => break,
            }
        }
        watcher.stop().await.ok();
        events
    }

    /// A real codex rollout sample, parsed by the REAL `CodexSessionWatcher` and
    /// fed through the production fusion feed into a `RecordingSession`'s
    /// `EventFusionBuffer`, must produce tool_use / tool_result / thought
    /// `RecAgentEvent`s in the AHR — not only SESSION_INFO metadata.
    #[tokio::test(flavor = "multi_thread")]
    async fn test_recorder_fuses_session_file_events_into_ahr() {
        let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/dual_ui/codex.rollout.jsonl");
        assert!(fixture.exists(), "fixture missing: {}", fixture.display());

        let tmp = tempfile::tempdir().unwrap();
        // Copy under a codex-native rollout filename so the watcher parses it.
        let sample = tmp.path().join("rollout-2026-07-15T00-00-00-fm1.jsonl");
        std::fs::copy(&fixture, &sample).unwrap();

        let events = drain_codex_events(sample).await;
        assert!(!events.is_empty(), "codex watcher parsed no session events");

        // A RecordingSession writing to a temp AHR, with the fusion buffer on —
        // exactly the production configuration `ah agent record` now uses.
        let ahr_path = tmp.path().join("out.ahr");
        let writer = AhrWriter::create(&ahr_path, WriterConfig::default()).unwrap();
        let recorder_handle = std::thread::spawn(|| Ok(()));
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<PtyEvent>();
        drop(tx);
        let child_killer =
            Box::new(NoopChildKiller) as Box<dyn portable_pty::ChildKiller + Send + Sync>;
        let mut session =
            RecordingSession::new(None, recorder_handle, child_killer, rx, Some(writer), None);
        session.enable_fusion_buffer(FusionConfig::default());

        let mut tool_names: HashMap<String, String> = HashMap::new();
        for ev in &events {
            feed_session_file_event_into_fusion(&mut session, &mut tool_names, ev);
        }
        // Flush anything still buffered awaiting a (never-arriving) shim snapshot.
        session.flush_fusion_all().expect("flush fusion buffer");
        session.finalize().await.expect("finalize recording");

        // Read the AHR back and decode each RecAgentEvent payload as a contract
        // SessionEvent. Assert the real structured events are present.
        let mut reader = AhrReader::new(&ahr_path).unwrap();
        let ahr_events = reader.read_all_events().unwrap();

        let mut tool_uses = 0usize;
        let mut tool_results = 0usize;
        let mut thoughts = 0usize;
        for e in &ahr_events {
            if let AhrEvent::AgentEvent { payload, .. } = e {
                match serde_json::from_slice::<SessionEvent>(payload) {
                    Ok(SessionEvent::ToolUse(t)) => {
                        assert!(!t.tool_name.is_empty(), "tool_use must name a tool");
                        tool_uses += 1;
                    }
                    Ok(SessionEvent::ToolResult(_)) => tool_results += 1,
                    Ok(SessionEvent::Thought(th)) => {
                        assert!(!th.thought.is_empty(), "thought must carry text");
                        thoughts += 1;
                    }
                    _ => {}
                }
            }
        }

        assert!(
            tool_uses >= 1,
            "AHR must carry >=1 tool_use RecAgentEvent (got {tool_uses}); events={}",
            ahr_events.len()
        );
        assert!(
            tool_results >= 1,
            "AHR must carry >=1 tool_result RecAgentEvent (got {tool_results})"
        );
        assert!(
            thoughts >= 1,
            "AHR must carry >=1 thought RecAgentEvent (got {thoughts})"
        );
    }

    /// FM1 (passthrough): the SAME enrichment must hold on the headless
    /// `execute_with_passthrough_api` path — a REAL `PassthroughRecorder`
    /// running a real PTY child, with the REAL `CodexSessionWatcher` (discovered
    /// via `spawn_recorder_session_watcher`) feeding parsed events through the
    /// new `SessionEventFeed` channel into the recorder's OWN fusion buffer. The
    /// resulting `.ahr` must carry real tool_use / tool_result / thought
    /// `RecAgentEvent`s, not just PTY RecData + SESSION_INFO metadata.
    ///
    /// Unix-only: it spawns `/bin/sh` as the recorded child (the passthrough
    /// recorder's PTY backend). On Windows the launch path is the piped backend,
    /// which the same wiring feeds identically; this test just picks a portable
    /// child.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn test_passthrough_recorder_fuses_session_file_events_into_ahr() {
        use ah_recorder::passthrough_recorder::{
            PassthroughRecorder, PassthroughRecorderConfig, SessionEventFeed,
        };

        let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/dual_ui/codex.rollout.jsonl");
        assert!(fixture.exists(), "fixture missing: {}", fixture.display());

        let tmp = tempfile::tempdir().unwrap();
        let sample = tmp.path().join("rollout-2026-07-15T00-00-00-fm1pt.jsonl");
        std::fs::copy(&fixture, &sample).unwrap();

        // Parse the rollout with the REAL CodexSessionWatcher — the same watcher
        // the launcher's `spawn_recorder_session_watcher` drives (that end-to-end
        // discovery path is covered by
        // `crates/ah-cli/tests/fm1_recorder_fusion_e2e.rs`). Here we exercise the
        // recorder-side feed API deterministically.
        let events = drain_codex_events(sample).await;
        assert!(!events.is_empty(), "codex watcher parsed no session events");

        let ahr_path = tmp.path().join("out.ahr");
        // A short-lived real PTY child so `run()` drives the real spawned event
        // loop, whose new feed arm routes the fed events into the fusion buffer.
        let config = PassthroughRecorderConfig {
            command: "/bin/sh".to_string(),
            args: vec!["-c".into(), "printf 'hello\\n'".into()],
            out_file: Some(ahr_path.clone()),
            session_socket_path: None,
            session_socket_grace_period_ms: 0,
            ..Default::default()
        };

        let mut recorder = PassthroughRecorder::start(config).await.unwrap();
        // Persist the monitoring-capabilities profile (event_fusion=full) into
        // the AHR before run, exactly as the launcher does when the watcher is
        // active.
        let caps_payload = serde_json::to_vec(&monitoring_capabilities_session_event(
            None,
            false,
            false,
            SecretShieldingPosture::Off,
            true,
        ))
        .unwrap();
        recorder.write_session_info_record(0, caps_payload).unwrap();

        // Install the feed channel BEFORE run(), exactly as the launcher does,
        // and enqueue every watcher-parsed event through the production lowering.
        // The spawned event loop drains and fuses these; dropping the sender lets
        // the drain terminate cleanly.
        let feed_tx = recorder.session_event_feed_sender();
        let mut tool_names: HashMap<String, String> = HashMap::new();
        for ev in &events {
            let Some((event, tag, tool_use_id, expects_snapshot)) =
                fusion_feed_from_session_file_event(ev, &mut tool_names)
            else {
                continue;
            };
            let payload = serde_json::to_vec(&event).unwrap();
            feed_tx
                .send(SessionEventFeed {
                    tool_use_id,
                    event_kind_tag: tag,
                    payload,
                    expects_snapshot,
                })
                .await
                .expect("feed session event into passthrough recorder");
        }
        drop(feed_tx);

        // Drive the real recorder to completion (recorder is !Send; await it
        // directly rather than spawning).
        tokio::time::timeout(Duration::from_secs(30), recorder.run())
            .await
            .expect("recorder timed out")
            .expect("recorder run failed");

        // Read the AHR back and assert the real structured events are present.
        let mut reader = AhrReader::new(&ahr_path).unwrap();
        let ahr_events = reader.read_all_events().unwrap();

        let mut tool_uses = 0usize;
        let mut tool_results = 0usize;
        let mut thoughts = 0usize;
        let mut event_fusion_full = false;
        for e in &ahr_events {
            if let AhrEvent::AgentEvent { payload, .. } = e {
                match serde_json::from_slice::<SessionEvent>(payload) {
                    Ok(SessionEvent::ToolUse(t)) => {
                        assert!(!t.tool_name.is_empty(), "tool_use must name a tool");
                        tool_uses += 1;
                    }
                    Ok(SessionEvent::ToolResult(_)) => tool_results += 1,
                    Ok(SessionEvent::Thought(th)) => {
                        assert!(!th.thought.is_empty(), "thought must carry text");
                        thoughts += 1;
                    }
                    Ok(SessionEvent::Orchestration(o)) if o.kind == b"monitoring_capabilities" => {
                        if let Some(payload) = o.payload.as_ref() {
                            let v: serde_json::Value = serde_json::from_slice(payload).unwrap();
                            if v["monitoring"]["event_fusion"] == "full" {
                                event_fusion_full = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        assert!(
            tool_uses >= 1,
            "passthrough AHR must carry >=1 tool_use RecAgentEvent (got {tool_uses}); events={}",
            ahr_events.len()
        );
        assert!(
            tool_results >= 1,
            "passthrough AHR must carry >=1 tool_result RecAgentEvent (got {tool_results})"
        );
        assert!(
            thoughts >= 1,
            "passthrough AHR must carry >=1 thought RecAgentEvent (got {thoughts})"
        );
        assert!(
            event_fusion_full,
            "passthrough AHR monitoring capabilities must report event_fusion=full when watcher active"
        );
    }
}

#[cfg(all(test, unix))]
mod passthrough_otel_tests;

/// OpenTelemetry M7 on the foreground recorder (`execute`, `ah agent record`
/// without `--passthrough`): it samples its recorded process's tree as the
/// passthrough recorder does (`passthrough_otel_tests`, which holds the
/// shared workload).
///
/// The one stand-in is the in-process OTLP collector (no network, no vendor
/// account). The recorder's dependencies are the production headless ones
/// (`ah_cli::tui::TuiArgs::get_headless_record_dependencies` builds the same
/// set: an in-memory catalog, the local agent catalog, the null task
/// manager), which a headless recording does not consult; the agent is a
/// real shell under a real PTY, its work real processes and files.
#[cfg(all(test, target_os = "linux"))]
mod foreground_resource_sampler_tests {
    use super::passthrough_otel_tests::m7::{
        WRITTEN, busy_script, cpu_points, disk_backed_dir, io_bytes, peak,
    };
    use super::*;
    use ah_otel::test_support::{OtlpHttpReceiver, TestLog};

    /// The foreground recorder starts its agent under the command
    /// supervisor by re-executing its own image (`/proc/self/exe` with
    /// `ah_proc_contain::command_supervisor::ARGUMENT`), which here is this
    /// test binary, not `ah`. So this binary serves that re-exec the way
    /// `ah`'s `main` does — the production supervisor, before any runtime
    /// thread starts — and exits with its code; in every other process it
    /// does nothing.
    #[ctor::ctor]
    fn serve_the_command_supervisor_re_exec() {
        match ah_proc_contain::command_supervisor::run_if_requested() {
            Ok(Some(exit)) => std::process::exit(exit.code),
            Ok(None) => {}
            Err(error) => {
                // The supervisor's stderr is the agent's terminal; there is
                // no logger in this pre-main hook.
                use std::io::Write as _;
                let _ = writeln!(std::io::stderr(), "command supervisor: {error}");
                std::process::exit(126);
            }
        }
    }

    async fn headless_record_dependencies() -> TuiDependencies {
        let db_manager = ah_core::DatabaseManager::with_path("sqlite::memory:")
            .await
            .expect("in-memory database");
        let registry = ah_core::RepositoryRegistry::new(
            db_manager.database().clone(),
            ah_core::RepositoryRegistryConfig::default(),
        )
        .expect("repository registry");
        let workspace_files: Arc<dyn ah_core::WorkspaceFilesEnumerator> =
            Arc::new(ah_core::EmptyWorkspaceFilesEnumerator);
        TuiDependencies {
            workspace_terms: Arc::new(ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(
                &workspace_files,
            ))),
            workspace_files,
            workspace_workflows: Arc::new(ah_workflows::WorkflowProcessor::new(
                ah_workflows::WorkflowConfig::default(),
            )),
            task_manager: crate::acp_client::NullTaskManager::new(),
            session_launcher: None,
            repositories_enumerator: Arc::new(ah_core::LocalRepositoriesEnumerator::new(Arc::new(
                registry,
            ))),
            branches_enumerator: Arc::new(ah_core::LocalBranchesEnumerator::new(db_manager)),
            agents_enumerator: Arc::new(ah_core::LocalAgentCatalog::new(
                ah_core::LocalAgentCatalogConfig {
                    executable_paths: vec![],
                    health_check_timeout: Duration::from_secs(5),
                    query_third_party_apis: false,
                    cache_ttl: Duration::from_secs(300),
                    experimental_features: vec![],
                },
            )),
            settings: crate::settings::Settings::default(),
            tui_config: Default::default(),
            current_repository: None,
            experimental_features: vec![],
            terminal_config: None,
            account_limits: None,
            inbox: None,
            account_picker: None,
            open_targets: None,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn foreground_recorder_samples_its_agents_cpu_and_io_to_the_otlp_collector() {
        let mut log = TestLog::new("foreground-recorder-resource-sampler");
        let receiver = OtlpHttpReceiver::start().await;
        let telemetry_emitter = super::passthrough_otel_tests::emitter(&receiver);
        let dir = disk_backed_dir();
        let tmp = tempfile::tempdir().expect("tempdir");
        let out_file = tmp.path().join("out.ahr");
        let mut args = super::session_metadata_tests::minimal_record_args();
        args.command = "/bin/sh".to_string();
        args.args = vec!["-c".to_string(), busy_script(dir.path())];
        args.headless = true;
        args.out_file = Some(out_file.clone());
        args.otel = Some(ah_recorder::telemetry::RecorderOtelSetup {
            emitter: telemetry_emitter.clone(),
            attributes: ah_recorder::telemetry::SessionAttributes {
                session_id: Some("sess-fg".into()),
                role: Some("implementer".into()),
                ..Default::default()
            },
        });
        let deps = headless_record_dependencies().await;
        let recording = tokio::task::spawn_blocking(move || {
            // The recorder is !Send; it runs on a thread of its own.
            tokio::runtime::Handle::current().block_on(execute(deps, args))
        });
        let result = tokio::time::timeout(Duration::from_secs(120), recording)
            .await
            .expect("the recorder exits")
            .expect("recorder thread");
        log.record("recorder result", &result);
        result.expect("the foreground recording succeeds");
        assert!(
            telemetry_emitter.pipeline().flush(Duration::from_secs(20)).await,
            "flush"
        );

        let cpu = cpu_points(&receiver, "sess-fg");
        let written = io_bytes(&receiver, "sess-fg", "write");
        let read = io_bytes(&receiver, "sess-fg", "read");
        log.record("metrics", (&cpu, &written, &read));
        assert!(peak(&cpu) > 0.0, "{cpu:?}");
        let written = written.expect("ah.session.io.bytes write");
        assert!(
            written >= WRITTEN as f64,
            "write bytes {written} < the {WRITTEN} bytes the grandchild wrote"
        );
        assert!(read.is_some(), "ah.session.io.bytes read");

        // Negative control: the recorded terminal output is the child's,
        // byte for byte (the PTY turns each newline into CR LF).
        let output: Vec<u8> = ah_recorder::AhrReader::new(&out_file)
            .and_then(|mut reader| reader.read_all_events())
            .expect("read the recording")
            .into_iter()
            .filter_map(|event| match event {
                ah_recorder::AhrEvent::Data { data, .. } => Some(data),
                _ => None,
            })
            .flatten()
            .collect();
        log.record("terminal output", String::from_utf8_lossy(&output));
        assert_eq!(String::from_utf8_lossy(&output), "m7-begin\r\nm7-end\r\n");
    }
}

#[cfg(test)]
mod native_session_lease_tests {
    //! The native-session ownership lease degrades on contention instead of
    //! failing the launch.

    use super::prepare_native_session_lease;
    use ah_core::observed_events::AgentType;

    fn claude_env(home: &std::path::Path) -> Vec<(String, String)> {
        vec![(
            "CLAUDE_CONFIG_DIR".to_string(),
            home.to_string_lossy().into_owned(),
        )]
    }

    /// Two concurrent recorders on one agent home and one workspace never fail
    /// the second launch.
    ///
    /// `ah implement --loop rigid` fans its reviewers out concurrently into the
    /// same in-place workspace with the same agent, so this is its normal shape,
    /// not an edge case. Failing the second launch failed the whole campaign.
    ///
    /// What the second gets depends on the agent's session map
    /// (`specs/AHR-Event-Fusion.md` § "Native Session Ownership Invariant",
    /// rule 3; NI-M8, operator decision 2026-11-12): Claude Code declares one,
    /// so its second recorder joins the first and ingests its own sessions,
    /// and every recording runs its own ledger; an agent without one (Gemini
    /// CLI) cannot tell the two recordings' sessions apart, so its second
    /// recorder declines to ingest rather than mis-attribute.
    #[test]
    fn a_contended_lease_never_fails_the_launch() {
        let temp = tempfile::TempDir::new().expect("create lease fixture");
        let workspace = temp.path().join("workspace");
        let home = temp.path().join("claude-home");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        std::fs::create_dir_all(&home).expect("create home");
        let env = claude_env(&home);

        let first =
            prepare_native_session_lease(&AgentType::ClaudeCode, &env, &workspace, None, None)
                .expect("the first recorder takes the lease");
        assert!(first.is_some(), "the first recorder must ingest natively");
        let second =
            prepare_native_session_lease(&AgentType::ClaudeCode, &env, &workspace, None, None)
                .expect("a contended lease must not fail the launch");
        assert!(
            second.is_some(),
            "Claude Code's second recorder joins the first and ingests its own sessions"
        );

        let gemini_home = temp.path().join("gemini-home");
        std::fs::create_dir_all(&gemini_home).expect("create the Gemini home");
        let gemini_env = vec![(
            "HOME".to_string(),
            gemini_home.to_string_lossy().into_owned(),
        )];
        let gemini_first =
            prepare_native_session_lease(&AgentType::Gemini, &gemini_env, &workspace, None, None)
                .expect("the first recorder takes the lease");
        assert!(
            gemini_first.is_some(),
            "the first recorder must ingest natively"
        );
        let gemini_second =
            prepare_native_session_lease(&AgentType::Gemini, &gemini_env, &workspace, None, None)
                .expect("a contended lease must not fail the launch");
        assert!(
            gemini_second.is_none(),
            "an agent without a session map declines to ingest rather than mis-attribute"
        );

        // Releasing the first lease lets the next recorder ingest again, so the
        // degradation is per-launch and not sticky.
        drop(gemini_first);
        let gemini_third =
            prepare_native_session_lease(&AgentType::Gemini, &gemini_env, &workspace, None, None)
                .expect("an uncontended lease is still taken");
        assert!(gemini_third.is_some());
    }

    /// A different workspace is a different lease, so the common case — two
    /// campaigns in two checkouts — still ingests on both sides.
    #[test]
    fn a_different_workspace_is_a_different_lease() {
        let temp = tempfile::TempDir::new().expect("create lease fixture");
        let home = temp.path().join("claude-home");
        std::fs::create_dir_all(&home).expect("create home");
        let env = claude_env(&home);

        let mut plans = Vec::new();
        for name in ["one", "two"] {
            let workspace = temp.path().join(name);
            std::fs::create_dir_all(&workspace).expect("create workspace");
            let plan =
                prepare_native_session_lease(&AgentType::ClaudeCode, &env, &workspace, None, None)
                    .expect("independent workspaces do not contend");
            assert!(plan.is_some(), "{name} must ingest natively");
            plans.push(plan);
        }
    }
}

/// The session's activity state, decided in the recorder
/// (`specs/Session-Activity-States.md` § Where the state is computed and how
/// it travels, NI-M3): Claude Code's transcript task ledger feeds the
/// session's activity record, and the publisher turns the record into a
/// `session.activity.state` on every change and the turn-end park once
/// `waiting_on_operator` has held for the quiet period.
///
/// It runs only for Claude Code with its session-file watcher, the one agent
/// whose sub-agents and background work the ledger reads. Every other launch
/// parks on its turn-end hook at once, as before, and the REST server reads
/// its state from that park (`legacy-park`).
struct SessionStateFeed {
    ledger: ah_agent_activity::ClaudeTaskLedger,
    publisher: ah_agent_activity::StatePublisher,
    /// When the clock last reached the tracker ([`Self::tick`]).
    last_tick_ms: u64,
    /// The watcher's [`ah_agents::NativeSessionWatchPlan::main_transcript_followed`].
    followed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Whether the ledger's classes have been made known: once the watcher
    /// follows the agent's main transcript (Session-Activity-States.md T0).
    classes_observed: bool,
    /// Whether the watcher's flag has been seen set: a flag that clears
    /// after it means the watcher stopped following (it failed closed).
    seen_followed: bool,
    /// Whether the ledger's classes have been withdrawn because the watcher
    /// stopped following the main transcript (T0): for good.
    classes_withdrawn: bool,
    /// What to write to the recording only, before the next events the feed
    /// emits: each applied line's ledger projection, and the rebuild's
    /// report (Session-Activity-States.md T10).
    to_record: Vec<SessionEvent>,
    /// The rebuild from the recording this runner continues could not be
    /// read: the ledger's classes stay unobservable until the followed
    /// transcript reaches a quiescent turn end (T10). `None` once they are
    /// known, and for a runner whose rebuild is complete or that continues
    /// nothing.
    incomplete_rebuild: Option<IncompleteRebuild>,
}

/// What a runner whose ledger rebuild is incomplete watches for: the first
/// turn end, once T0 holds, at which the ledger reports every class empty
/// from this runner's own lines alone (Session-Activity-States.md T10, the
/// manager's answer of 2026-11-14).
struct IncompleteRebuild {
    /// The ledger's classes as this runner's own lines report them: every
    /// signal the feed applies, applied to a record that observes them all
    /// from the start. The session's record cannot answer this, since an
    /// unobservable class turns known on the first signal that reads it.
    own_lines: ah_agent_activity::ActivityTracker,
    /// Set by [`SessionStateFeed::observe_followed`] when T0 holds and every
    /// watcher event has been applied, for the step it runs in to check the
    /// turn end against the session's record.
    check: bool,
}

impl IncompleteRebuild {
    fn new() -> Self {
        Self {
            own_lines: ah_agent_activity::ActivityTracker::new(
                ah_agent_activity::ClaudeTaskLedger::observability(),
            ),
            check: false,
        }
    }

    /// Whether the ledger reports every class empty: no tool call,
    /// sub-agent, Monitor, background command or wakeup open, nothing queued.
    fn quiescent(&self) -> bool {
        let record = self.own_lines.record();
        [
            &record.tool_executions,
            &record.sub_agents,
            &record.watchers,
            &record.background,
            &record.schedules,
            &record.queued_input,
        ]
        .iter()
        .all(|class| class.items().is_empty())
    }
}

/// Whether `event` is written to the recording only, and never sent to the
/// daemon or viewers: a transcript line's ledger projection, the ledger's
/// rebuild report (Session-Activity-States.md T10), and what native-session
/// discovery decided and how it watches ([`NativeAttributionRecorder`]).
fn is_recording_only(event: &SessionEvent) -> bool {
    matches!(event, SessionEvent::SessionActivityObservation(observed)
        if observed.name == ah_agent_activity::LEDGER_LINE_EVENT.as_bytes()
            || observed.name == ah_agent_activity::LEDGER_REBUILT_EVENT.as_bytes()
            || observed.name == ah_agents::NATIVE_ATTRIBUTION_EVENT.as_bytes()
            || observed.name == ah_agents::NATIVE_DISCOVERY_WATCH_EVENT.as_bytes())
}

/// The attribution decisions a recording writes to its AHR
/// (`specs/AHR-Event-Fusion.md` § Native Session Ownership Invariant, rule
/// 3, "Each attribution decision is recorded in the AHR"; operator decision,
/// 2026-11-13): those its watcher's discovery takes, or the one decision of a
/// recording that runs without native ingestion because its agent declares
/// no session map and another recording holds its tuple. Every agent's
/// recording writes them, not only Claude Code's.
///
/// It also writes discovery's watch reports (§ "Discovery watch reports"):
/// why the watcher runs on its timer, and when it watches again.
struct NativeAttributionRecorder {
    /// The watcher plan's log, for a recording that watches.
    log: Option<ah_agents::AttributionLog>,
    /// Decisions taken before the watcher runs, written first.
    pending: Vec<ah_agents::AttributionRecord>,
    /// The watcher plan's watch reports, for a recording that watches.
    watch: Option<ah_agents::DiscoveryWatchLog>,
}

impl NativeAttributionRecorder {
    /// For a recording whose watcher runs `plan`; `contended` when its watcher
    /// was to run and it has no plan, because another recording holds the
    /// tuple of an agent without a session map
    /// ([`prepare_native_session_lease`]).
    fn new(plan: Option<&ah_agents::NativeSessionWatchPlan>, contended: bool) -> Self {
        Self {
            log: plan.map(ah_agents::NativeSessionWatchPlan::attribution_log),
            pending: if contended && plan.is_none() {
                vec![ah_agents::AttributionRecord::without_native_ingestion()]
            } else {
                Vec::new()
            },
            watch: plan.map(ah_agents::NativeSessionWatchPlan::discovery_watch_log),
        }
    }

    /// The `session.native.attribution` observations of the decisions taken
    /// since the last call, then the `session.native.discovery-watch` ones of
    /// the reports made since, each oldest first. They go to the recording only
    /// ([`is_recording_only`]).
    fn take_events(&mut self) -> Vec<SessionEvent> {
        let mut records = std::mem::take(&mut self.pending);
        records.extend(self.log.as_ref().map(ah_agents::AttributionLog::drain).unwrap_or_default());
        let reports =
            self.watch.as_ref().map(ah_agents::DiscoveryWatchLog::drain).unwrap_or_default();
        let now_ms = session_state_clock_ms();
        records
            .iter()
            .map(|record| (ah_agents::NATIVE_ATTRIBUTION_EVENT, record.payload()))
            .chain(
                reports
                    .iter()
                    .map(|report| (ah_agents::NATIVE_DISCOVERY_WATCH_EVENT, report.payload())),
            )
            .map(|(name, payload)| {
                SessionEvent::session_activity_observation(name, payload, now_ms)
            })
            .collect()
    }
}

/// Names a file holding how many milliseconds the session-state clock runs
/// ahead of the wall clock. Test-only, like `_AH_TEST_HOME`: the session-state
/// scenarios advance time by minutes or hours between steps (`advance:`,
/// specs/Scenario-Format.md § Session-state scenarios), and the end-to-end
/// play under the real recorder moves this offset instead of waiting
/// (crates/ah-cli/tests/session_state_scenarios_e2e.rs). Unset, the clock is
/// the wall clock.
const TEST_STATE_CLOCK_OFFSET_ENV: &str = "_AH_TEST_STATE_CLOCK_OFFSET_FILE";

/// The clock of the session's activity state, in epoch milliseconds: the
/// turn-end park's time, the ticks that expire deadlines and the time of
/// what the state feed emits. The wall clock, plus the test offset of
/// [`TEST_STATE_CLOCK_OFFSET_ENV`] when one is set.
fn session_state_clock_ms() -> u64 {
    let wall = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let offset = std::env::var_os(TEST_STATE_CLOCK_OFFSET_ENV)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| text.trim().parse::<u64>().ok())
        .unwrap_or(0);
    wall.saturating_add(offset)
}

/// How often the clock reaches the tracker, to expire deadlines (T3, T7, T8,
/// T9) and to end a turn end's quiet period.
const SESSION_STATE_TICK_MS: u64 = 1_000;

impl SessionStateFeed {
    /// The feed of a launch whose watcher runs (OD-19 (c) otherwise), given
    /// the watcher's flag that says it follows the agent's main transcript.
    ///
    /// `rebuild` is what a runner that continues a recording read of its
    /// ledger (Session-Activity-States.md T10): the projections are replayed
    /// into the ledger now, before any line of this runner's watcher. A
    /// rebuild that could not be read keeps the classes unobservable until a
    /// quiescent turn end ([`IncompleteRebuild`]).
    fn for_launch(
        agent_software: Option<&str>,
        followed: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
        rebuild: Option<&crate::runner_adopt::LedgerRebuild>,
    ) -> Option<Self> {
        let claude = agent_software
            .and_then(ah_agent_activity::declaration_for_software)
            .is_some_and(|declaration| declaration.agent == "claude-code");
        let followed = followed.filter(|_| claude)?;
        let mut feed = Self {
            ledger: ah_agent_activity::ClaudeTaskLedger::default(),
            publisher: ah_agent_activity::StatePublisher::new(
                ah_agent_activity::StateSource::ClaudeTaskLedger,
            ),
            last_tick_ms: 0,
            followed,
            classes_observed: false,
            seen_followed: false,
            classes_withdrawn: false,
            to_record: Vec::new(),
            incomplete_rebuild: None,
        };
        match rebuild {
            None => {}
            Some(crate::runner_adopt::LedgerRebuild::Read(projections)) => {
                for (projection, recorded_at_ms) in projections {
                    feed.ledger.replay_projection(projection, *recorded_at_ms);
                }
                // The lines were the previous runner's agent's, which has
                // exited before this runner starts its own (T6).
                feed.ledger.process_ended();
                info!(
                    projections = projections.len(),
                    "rebuilt the task ledger from the recording this runner continues"
                );
                feed.to_record.push(SessionEvent::session_activity_observation(
                    ah_agent_activity::LEDGER_REBUILT_EVENT,
                    serde_json::json!({ "projections": projections.len() }).to_string(),
                    session_state_clock_ms(),
                ));
            }
            Some(crate::runner_adopt::LedgerRebuild::Unreadable(_)) => {
                feed.incomplete_rebuild = Some(IncompleteRebuild::new());
            }
        }
        Some(feed)
    }

    /// The signals of one watcher event. A record that holds several content
    /// blocks becomes several events with the same raw line, and a record
    /// Claude Code wrote again arrives a second time as a copy; only the
    /// first part of the first copy is read, so each record reaches the
    /// ledger once (a launch read twice would reopen a finished sub-agent).
    fn transcript_signals(
        &mut self,
        event: &ah_agents::SessionFileEvent,
        now_ms: u64,
    ) -> Vec<ah_agent_activity::Signal> {
        if ah_agents::ClaudeCodeSessionWatcher::is_record_written_again(event) {
            return Vec::new();
        }
        let (Some(raw), 0) = (&event.raw_json, event.record_part) else {
            return Vec::new();
        };
        let Ok(line) = serde_json::from_str::<serde_json::Value>(raw) else {
            return Vec::new();
        };
        // What the ledger reads of the line goes to the recording, so a
        // runner that continues it can rebuild the ledger (T10).
        if let Some(projection) = ah_agent_activity::ledger_projection(&line) {
            self.to_record.push(SessionEvent::session_activity_observation(
                ah_agent_activity::LEDGER_LINE_EVENT,
                projection.to_string(),
                now_ms,
            ));
        }
        let sidechain =
            line.get("isSidechain").and_then(serde_json::Value::as_bool).unwrap_or(false);
        self.ledger.signals(&line, sidechain, now_ms)
    }

    /// The clock signal, at most once per [`SESSION_STATE_TICK_MS`].
    fn tick(&mut self, now_ms: u64) -> Option<ah_agent_activity::Signal> {
        // Nine tenths: a 1 s interval that fires a little early still ticks.
        if now_ms.saturating_sub(self.last_tick_ms) < SESSION_STATE_TICK_MS * 9 / 10 {
            return None;
        }
        self.last_tick_ms = now_ms;
        Some(ah_agent_activity::Signal::Tick { now_ms })
    }

    /// Once, the ledger's classes as known, when the watcher has come to
    /// follow the agent's main transcript (Session-Activity-States.md T0)
    /// and `drained`: the caller, the one that applies the watcher's events,
    /// has applied every event it was sent (its receiver is empty), so no
    /// line read before the watcher caught up is applied after. Until then
    /// (no transcript taken, or the resumed one left in the pre-spawn
    /// baseline) they stay unobservable, never empty.
    ///
    /// A runner whose rebuild is incomplete (T10) makes them known only at a
    /// quiescent turn end, which the step this runs in checks against the
    /// session's record ([`Self::step`]); here it only arms that check.
    ///
    /// A watcher that stops following after it followed (it failed closed and
    /// cleared its flag) has the classes withdrawn, once and for good: they
    /// return to unobservable rather than keep the ledger's last counts, and
    /// nothing here makes them known again.
    fn observe_followed(&mut self, drained: bool) -> Vec<ah_agent_activity::Signal> {
        if self.classes_withdrawn {
            return Vec::new();
        }
        let following = self.followed.load(std::sync::atomic::Ordering::Relaxed);
        if self.seen_followed && !following {
            self.classes_withdrawn = true;
            self.incomplete_rebuild = None;
            warn!(
                "the session watcher no longer follows the agent's main transcript; the task \
                 ledger's classes are unobservable from here"
            );
            return vec![ah_agent_activity::Signal::ClassesWithdrawn(
                ah_agent_activity::ClaudeTaskLedger::observability(),
            )];
        }
        self.seen_followed |= following;
        if self.classes_observed || !drained || !following {
            return Vec::new();
        }
        if let Some(incomplete) = self.incomplete_rebuild.as_mut() {
            incomplete.check = true;
            return Vec::new();
        }
        self.classes_observed = true;
        vec![ah_agent_activity::Signal::ClassesObserved(
            ah_agent_activity::ClaudeTaskLedger::observability(),
        )]
    }

    /// What to emit for the record as it now stands.
    fn publish(
        &mut self,
        tracker: &ah_agent_activity::ActivityTracker,
        now_ms: u64,
    ) -> Vec<SessionEvent> {
        let update = self.publisher.observe(tracker, now_ms);
        let mut events = std::mem::take(&mut self.to_record);
        if let Some(payload) = update.payload {
            events.push(SessionEvent::session_activity_observation(
                ah_agent_activity::STATE_EVENT,
                payload.to_string(),
                now_ms,
            ));
        }
        if update.park {
            // An expired login parks under its own refinement (NI-AREQ3);
            // every other park the feed emits is a turn end.
            let kind = match update.park_kind {
                Some(ah_agent_activity::ParkKind::LoginExpired) => {
                    ah_rest_api_contract::AwaitingInputKind::LoginExpired
                }
                _ => ah_rest_api_contract::AwaitingInputKind::TurnEnded,
            };
            events.extend(SessionEvent::awaiting_input_pair(
                "claude-stop-hook",
                kind,
                now_ms,
            ));
        }
        if update.resume {
            events.push(SessionEvent::session_resumed(
                ah_rest_api_contract::SessionDeliverer::System,
                now_ms,
            ));
        }
        events
    }
}

/// Applies `signals` to the session's record and returns what its state feed
/// emits for the result (nothing without a feed). The locks are released
/// before the caller awaits anything.
fn apply_to_state_feed(
    feed: Option<&std::sync::Mutex<SessionStateFeed>>,
    activity: &std::sync::Mutex<ah_agent_activity::ActivityTracker>,
    signals: impl FnOnce(&mut SessionStateFeed, u64) -> Vec<ah_agent_activity::Signal>,
) -> Vec<SessionEvent> {
    let Some(feed) = feed else {
        return Vec::new();
    };
    let mut feed = feed.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut tracker = activity.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    feed.step(&mut tracker, signals)
}

impl SessionStateFeed {
    /// Applies `signals` (given the runner's clock) to `tracker` and returns
    /// what to emit for the result.
    fn step(
        &mut self,
        tracker: &mut ah_agent_activity::ActivityTracker,
        signals: impl FnOnce(&mut Self, u64) -> Vec<ah_agent_activity::Signal>,
    ) -> Vec<SessionEvent> {
        let now_ms = session_state_clock_ms();
        // The tracker's clock is the feed's ticks; with the flush running only
        // every few seconds when idle (`fusion_schedule`), bring it up to date
        // before applying what has just arrived, so a park or a deadline reads
        // the time it happened and not the last tick's.
        let mut applied: Vec<ah_agent_activity::Signal> = self.tick(now_ms).into_iter().collect();
        applied.extend(signals(self, now_ms));
        for signal in applied {
            if let Some(incomplete) = self.incomplete_rebuild.as_mut() {
                incomplete.own_lines.apply(signal.clone());
                // Nothing reads them; dropped so they do not accumulate.
                let _ = incomplete.own_lines.take_discrepancies();
            }
            tracker.apply(signal);
        }
        if let Some(signal) = self.complete_at_quiescent_turn_end(tracker) {
            tracker.apply(signal);
        }
        self.publish(tracker, now_ms)
    }

    /// A turn boundary the caller applied to the session's record itself
    /// (the passthrough recorder's hooks), for what a runner whose rebuild
    /// is incomplete watches: the turn's end starts the T9 bound of the
    /// input still queued, as it does in the session's record.
    fn turn_boundary(&mut self, signal: &ah_agent_activity::Signal) {
        if let Some(incomplete) = self.incomplete_rebuild.as_mut() {
            incomplete.own_lines.apply(signal.clone());
            let _ = incomplete.own_lines.take_discrepancies();
        }
    }

    /// The ledger's classes as known, once, for a runner whose rebuild is
    /// incomplete (T10): when [`Self::observe_followed`] armed the check in
    /// this step (T0 holds, every event applied), the session's turn has
    /// ended, and this runner's own lines leave every class empty.
    fn complete_at_quiescent_turn_end(
        &mut self,
        tracker: &ah_agent_activity::ActivityTracker,
    ) -> Option<ah_agent_activity::Signal> {
        let incomplete = self.incomplete_rebuild.as_mut()?;
        if !std::mem::take(&mut incomplete.check)
            || tracker.record().turn != ah_agent_activity::Turn::Ended
            || !incomplete.quiescent()
        {
            return None;
        }
        self.incomplete_rebuild = None;
        self.classes_observed = true;
        info!(
            "the ledger rebuild was incomplete; the followed transcript reached a quiescent turn \
             end, so the ledger's classes are known from here"
        );
        Some(ah_agent_activity::Signal::ClassesObserved(
            ah_agent_activity::ClaudeTaskLedger::observability(),
        ))
    }
}

/// Forwards what the state feed emitted, in order (the passthrough recorder).
async fn forward_state_feed_events(
    feed: &PassthroughFeed,
    events: Option<&mpsc::Sender<SessionEvent>>,
    emitted: Vec<SessionEvent>,
) {
    for event in emitted {
        let events = events.filter(|_| !is_recording_only(&event));
        if let Err(error) = forward_passthrough_activity(feed, events, event).await {
            warn!(%error, "Failed to forward the session's activity state");
        }
    }
}

/// Applies one signal to the session's activity record, then forwards what the
/// record now holds: a snapshot when `snapshot` is set (a turn's end, the
/// checkpoint point), and every discrepancy logged since the last call (LU-M5).
/// The lock is released before anything is awaited.
async fn apply_activity_and_forward(
    activity: &std::sync::Mutex<ah_agent_activity::ActivityTracker>,
    signal: ah_agent_activity::Signal,
    snapshot: bool,
    feed: &PassthroughFeed,
    events: Option<&mpsc::Sender<SessionEvent>>,
) {
    let (snapshot_json, discrepancies) = {
        let mut tracker = activity.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        tracker.apply(signal);
        let snapshot_json = snapshot.then(|| ah_agent_activity::snapshot_json(tracker.record()));
        (snapshot_json, tracker.take_discrepancies())
    };
    let now = chrono::Utc::now().timestamp_millis() as u64;
    if let Some(snapshot) = snapshot_json {
        let event = SessionEvent::session_activity_observation(
            ah_agent_activity::SNAPSHOT_EVENT,
            snapshot,
            now,
        );
        if let Err(error) = forward_passthrough_activity(feed, events, event).await {
            warn!(%error, "Failed to forward the activity snapshot");
        }
    }
    for discrepancy in discrepancies {
        let payload = serde_json::to_string(&discrepancy).unwrap_or_default();
        let event = SessionEvent::session_activity_observation(
            ah_agent_activity::DISCREPANCY_EVENT,
            payload,
            now,
        );
        if let Err(error) = forward_passthrough_activity(feed, events, event).await {
            warn!(%error, "Failed to forward an activity discrepancy");
        }
    }
}

/// The activity signals a native question pipe event means for the session's
/// record (LU-M5): a question the agent is blocked on keeps its turn open and
/// shows on the screen, and a resume closes the question.
///
/// The pipe resumes once the question has left the screen (NI-M3), so the
/// resume puts the record's screen back to what it showed before the question
/// ([`ah_agent_activity::ActivityTracker::ui_before_question`]). In the
/// native recorder that is `Ui::Unknown`, since nothing else reads the screen
/// into the record, and a checkpoint keeps erring toward waiting (OD-19).
/// Without it the record kept `Ui::Question` and the published state stayed
/// `waiting_on_operator` after the operator answered.
///
/// The resume reopens the turn only if no turn end arrived since the
/// question: the operator's answer can let the agent finish its turn (the
/// `Stop` hook) before the pipe's settle or safety tick notices that the
/// question left the screen, and restarting that ended turn would leave the
/// session `working` until its next turn.
fn signals_for_pipe_event(
    event: &SessionEvent,
    activity: &ah_agent_activity::ActivityTracker,
) -> Vec<ah_agent_activity::Signal> {
    match event {
        SessionEvent::SessionAwaitingInputKind(kind)
            if kind.kind == ah_rest_api_contract::AwaitingInputKind::QuestionPending =>
        {
            vec![ah_agent_activity::Signal::Parked(
                ah_agent_activity::ParkKind::QuestionPending,
            )]
        }
        SessionEvent::SessionResumed(_) => {
            let mut signals = Vec::new();
            if activity.record().ui == ah_agent_activity::Ui::Question {
                signals.push(ah_agent_activity::Signal::Screen(
                    activity
                        .ui_before_question()
                        .cloned()
                        .unwrap_or(ah_agent_activity::Ui::Unknown),
                ));
            }
            if activity.record().turn != ah_agent_activity::Turn::Ended {
                signals.push(ah_agent_activity::Signal::TurnStarted);
            }
            signals
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod activity_wiring_tests {
    use super::*;

    /// A native question parks the turn open; its resume reopens the turn. The
    /// checkpoint is blocked by the question, and a question alone never reads as
    /// a turn end (LU-M5).
    #[test]
    fn a_question_park_blocks_the_checkpoint_until_it_resumes() {
        let mut activity =
            ah_agent_activity::ActivityTracker::new(ah_agent_activity::Observability::all());
        activity.apply(ah_agent_activity::Signal::TurnStarted);
        activity.apply(ah_agent_activity::Signal::Screen(
            ah_agent_activity::Ui::IdlePrompt,
        ));

        let park = SessionEvent::awaiting_input_pair(
            "native-question:1",
            ah_rest_api_contract::AwaitingInputKind::QuestionPending,
            1_000,
        );
        for signal in signals_for_pipe_event(&park[1], &activity) {
            activity.apply(signal);
        }
        assert!(!ah_agent_activity::is_safe_checkpoint(activity.record()));

        let resumed =
            SessionEvent::session_resumed(ah_rest_api_contract::SessionDeliverer::Human, 2_000);
        let signals = signals_for_pipe_event(&resumed, &activity);
        assert!(!signals.is_empty(), "a resume is a signal");
        for signal in signals {
            activity.apply(signal);
        }
        assert_eq!(activity.record().turn, ah_agent_activity::Turn::Running);
        assert_eq!(
            activity.record().ui,
            ah_agent_activity::Ui::IdlePrompt,
            "the screen the question was drawn over"
        );
    }

    /// NI-M3: the pipe resumes a question once it has left the screen, so the
    /// resume closes the question in the record as well as reopening the turn.
    /// Otherwise the published state stays `waiting_on_operator`
    /// (`native-question`) after the operator answered, and the session's
    /// view keeps that state although the park was released. The screen goes
    /// back to what the record held before the question: here nothing was
    /// observed (`Ui::Unknown`, as the native recorder holds it), so a
    /// checkpoint still errs toward waiting (OD-19), as for a session that
    /// never asked.
    #[test]
    fn a_question_resume_leaves_waiting_on_operator() {
        let mut activity =
            ah_agent_activity::ActivityTracker::new(ah_agent_activity::Observability::all());
        activity.apply(ah_agent_activity::Signal::TurnStarted);
        let park = SessionEvent::awaiting_input_pair(
            "native-question:1",
            ah_rest_api_contract::AwaitingInputKind::QuestionPending,
            1_000,
        );
        for signal in signals_for_pipe_event(&park[1], &activity) {
            activity.apply(signal);
        }
        assert_eq!(
            ah_agent_activity::session_state(&activity),
            ah_agent_activity::SessionState::WaitingOnOperator
        );
        let resumed =
            SessionEvent::session_resumed(ah_rest_api_contract::SessionDeliverer::Human, 2_000);
        for signal in signals_for_pipe_event(&resumed, &activity) {
            activity.apply(signal);
        }
        assert_eq!(activity.record().ui, ah_agent_activity::Ui::Unknown);
        assert_eq!(
            ah_agent_activity::session_state(&activity),
            ah_agent_activity::SessionState::Working
        );
    }

    /// NI-M3: the operator answers and the turn ends (the `Stop` hook) before
    /// the pipe notices that the question left the screen. The pipe's resume
    /// then closes the question but does not restart the turn the `Stop`
    /// ended, or the session would read `working` until its next turn.
    #[test]
    fn a_question_resume_after_the_turn_ended_does_not_restart_it() {
        let mut activity =
            ah_agent_activity::ActivityTracker::new(ah_agent_activity::Observability::all());
        activity.apply(ah_agent_activity::Signal::TurnStarted);
        let park = SessionEvent::awaiting_input_pair(
            "native-question:1",
            ah_rest_api_contract::AwaitingInputKind::QuestionPending,
            1_000,
        );
        for signal in signals_for_pipe_event(&park[1], &activity) {
            activity.apply(signal);
        }
        activity.apply(ah_agent_activity::Signal::ParkedAt {
            kind: ah_agent_activity::ParkKind::TurnEnded,
            at_ms: 3_000,
        });
        let resumed =
            SessionEvent::session_resumed(ah_rest_api_contract::SessionDeliverer::Human, 4_000);
        for signal in signals_for_pipe_event(&resumed, &activity) {
            activity.apply(signal);
        }
        assert_eq!(activity.record().turn, ah_agent_activity::Turn::Ended);
        assert_ne!(activity.record().ui, ah_agent_activity::Ui::Question);
        assert_eq!(
            ah_agent_activity::session_state(&activity),
            ah_agent_activity::SessionState::WaitingOnOperator
        );
    }

    /// Events the pipe emits that do not change the turn (the legacy park, the
    /// question payload) send no signal.
    #[test]
    fn other_pipe_events_send_no_signal() {
        let legacy = SessionEvent::session_awaiting_input("native-question:1", 1_000);
        let activity =
            ah_agent_activity::ActivityTracker::new(ah_agent_activity::Observability::all());
        assert!(signals_for_pipe_event(&legacy, &activity).is_empty());
    }

    /// LU-M5: the runner publishes the checkpoint as a
    /// `session.activity.checkpoint` observation when the blockers change, and
    /// only then.
    #[test]
    fn checkpoint_events_publish_only_changes() {
        let mut activity =
            ah_agent_activity::ActivityTracker::new(ah_agent_activity::Observability::all());
        let mut publisher = ah_agent_activity::CheckpointPublisher::new();
        activity.apply(ah_agent_activity::Signal::TurnStarted);
        let first = checkpoint_events(&mut publisher, &activity, 1_000);
        assert_eq!(first.len(), 1, "the first look publishes");
        assert!(
            checkpoint_events(&mut publisher, &activity, 2_000).is_empty(),
            "an unchanged record publishes nothing"
        );
        activity.apply(ah_agent_activity::Signal::Screen(
            ah_agent_activity::Ui::IdlePrompt,
        ));
        activity.apply(ah_agent_activity::Signal::Parked(
            ah_agent_activity::ParkKind::TurnEnded,
        ));
        assert_eq!(checkpoint_events(&mut publisher, &activity, 3_000).len(), 1);
    }

    /// Session-Activity-States.md T0: the feed makes the ledger's classes
    /// known only once the watcher's flag says it follows the agent's main
    /// transcript and the caller has applied every event it was sent, and
    /// only once; until then they stay unobservable. A launch without a
    /// watcher plan has no feed.
    #[test]
    fn the_state_feed_observes_the_ledger_classes_once_the_transcript_is_followed() {
        use std::sync::atomic::{AtomicBool, Ordering};
        assert!(SessionStateFeed::for_launch(Some("claude"), None, None).is_none());
        let followed = std::sync::Arc::new(AtomicBool::new(false));
        let mut feed = SessionStateFeed::for_launch(Some("claude"), Some(followed.clone()), None)
            .expect("Claude Code with a watcher has a feed");
        let mut tracker =
            ah_agent_activity::ActivityTracker::new(ah_agent_activity::Observability::none());
        let observed = |signals: &[ah_agent_activity::Signal]| {
            signals
                .iter()
                .filter(|signal| matches!(signal, ah_agent_activity::Signal::ClassesObserved(_)))
                .count()
        };
        let signals = feed.observe_followed(true);
        assert_eq!(observed(&signals), 0, "the watcher follows nothing yet");
        signals.into_iter().for_each(|signal| tracker.apply(signal));
        assert_eq!(
            tracker.record().watchers,
            ah_agent_activity::Observed::Unobservable
        );

        followed.store(true, Ordering::Relaxed);
        assert_eq!(
            observed(&feed.observe_followed(false)),
            0,
            "lines are still waiting to be applied"
        );
        let signals = feed.observe_followed(true);
        assert_eq!(observed(&signals), 1, "followed: the classes become known");
        signals.into_iter().for_each(|signal| tracker.apply(signal));
        assert_eq!(
            tracker.record().watchers,
            ah_agent_activity::Observed::Known(Vec::new())
        );
        assert_eq!(observed(&feed.observe_followed(true)), 0, "only once");
    }

    /// RA-M4: an idle recorder's flush runs every few seconds, so a step
    /// that applies what has just arrived first brings the tracker's clock up
    /// to date; a park or a deadline then reads the time it happened.
    #[test]
    fn a_step_brings_the_trackers_clock_up_to_date_before_what_arrived() {
        let followed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut feed = SessionStateFeed::for_launch(Some("claude"), Some(followed), None)
            .expect("Claude Code with a watcher has a feed");
        let mut tracker =
            ah_agent_activity::ActivityTracker::new(ah_agent_activity::Observability::none());
        assert_eq!(feed.last_tick_ms, 0);
        feed.step(&mut tracker, |_, _| Vec::new());
        assert!(
            feed.last_tick_ms > 0,
            "the clock was not brought up to date"
        );
        let first = feed.last_tick_ms;
        // Not again within the tick interval: the clock is ticked once a second at most.
        feed.step(&mut tracker, |_, _| Vec::new());
        assert_eq!(feed.last_tick_ms, first);
    }

    /// A runner that continues a recording (Session-Activity-States.md T10):
    /// one whose rebuild could not be read does not make the ledger's classes
    /// known once its watcher follows the transcript (only at a quiescent turn
    /// end, tested below); one that rebuilt
    /// reports it to the recording only, and makes them known as T0 says.
    #[test]
    fn a_continuing_runners_state_feed_waits_for_its_rebuild() {
        use std::sync::atomic::AtomicBool;
        let observes = |feed: &mut SessionStateFeed| {
            feed.observe_followed(true)
                .iter()
                .any(|signal| matches!(signal, ah_agent_activity::Signal::ClassesObserved(_)))
        };
        let followed = std::sync::Arc::new(AtomicBool::new(true));

        let unreadable = crate::runner_adopt::LedgerRebuild::Unreadable("truncated".into());
        let mut feed =
            SessionStateFeed::for_launch(Some("claude"), Some(followed.clone()), Some(&unreadable))
                .expect("a feed");
        assert!(
            !observes(&mut feed),
            "an unreadable rebuild keeps the classes unobservable"
        );

        let projection = ah_agent_activity::ledger_projection(&serde_json::json!({
            "type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": "t1", "name": "Monitor", "input": {}}]}
        }))
        .expect("projected");
        let read = crate::runner_adopt::LedgerRebuild::Read(vec![(projection, 1)]);
        let mut feed = SessionStateFeed::for_launch(Some("claude"), Some(followed), Some(&read))
            .expect("a feed");
        let tracker =
            ah_agent_activity::ActivityTracker::new(ah_agent_activity::Observability::none());
        let emitted = feed.publish(&tracker, 2);
        let rebuilt: Vec<&SessionEvent> = emitted
            .iter()
            .filter(|event| {
                matches!(event, SessionEvent::SessionActivityObservation(o)
                if o.name == ah_agent_activity::LEDGER_REBUILT_EVENT.as_bytes())
            })
            .collect();
        assert_eq!(
            rebuilt.len(),
            1,
            "the rebuild is reported once: {emitted:?}"
        );
        assert!(is_recording_only(rebuilt[0]), "to the recording only");
        assert!(
            observes(&mut feed),
            "rebuilt and followed: the classes become known"
        );
    }

    /// Decision 3 (`specs/AHR-Event-Fusion.md` rule 3, "Each attribution
    /// decision is recorded in the AHR"): a recording that runs without
    /// native ingestion because another holds its tuple (Gemini, no session
    /// map) writes one decision, with no session, not followed, `unknown`,
    /// to the recording only, and once; one that watches writes none until
    /// its watcher decides.
    #[test]
    fn test_ni_m8_a_recording_without_native_ingestion_records_unknown() {
        let temp = tempfile::TempDir::new().expect("create lease fixture");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        let env = vec![("HOME".to_owned(), temp.path().display().to_string())];
        let first = prepare_native_session_lease(
            &ah_core::observed_events::AgentType::Gemini,
            &env,
            &workspace,
            None,
            None,
        )
        .expect("the first recording takes the lease");
        let second = prepare_native_session_lease(
            &ah_core::observed_events::AgentType::Gemini,
            &env,
            &workspace,
            None,
            None,
        )
        .expect("the second degrades");
        assert!(first.is_some() && second.is_none());

        let mut watching = NativeAttributionRecorder::new(first.as_ref(), true);
        assert!(watching.take_events().is_empty(), "nothing decided yet");
        let mut without = NativeAttributionRecorder::new(second.as_ref(), true);
        let events = without.take_events();
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(is_recording_only(&events[0]), "to the recording only");
        let SessionEvent::SessionActivityObservation(observed) = &events[0] else {
            panic!("an observation: {events:?}");
        };
        assert_eq!(
            observed.name,
            ah_agents::NATIVE_ATTRIBUTION_EVENT.as_bytes()
        );
        let payload: serde_json::Value =
            serde_json::from_slice(&observed.payload).expect("JSON payload");
        assert_eq!(
            payload,
            serde_json::json!({
                "native_session_id": null, "transcript": null,
                "followed": false, "reason": "unknown"
            })
        );
        assert!(without.take_events().is_empty(), "written once");
    }

    /// A runner whose rebuild could not be read (Session-Activity-States.md
    /// T10, the manager's answer of 2026-11-14), driven as the recorders
    /// drive it: transcript lines and turn boundaries, then the watcher
    /// loop's T0 check.
    struct ContinuingRunner {
        feed: SessionStateFeed,
        tracker: ah_agent_activity::ActivityTracker,
        followed: std::sync::Arc<std::sync::atomic::AtomicBool>,
        /// The native recorder applies a hook's boundary through the feed's
        /// step; the passthrough one applies it to the record itself.
        native: bool,
    }

    impl ContinuingRunner {
        fn new(native: bool) -> Self {
            let followed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let unreadable = crate::runner_adopt::LedgerRebuild::Unreadable("cut".into());
            let feed = SessionStateFeed::for_launch(
                Some("claude"),
                Some(followed.clone()),
                Some(&unreadable),
            )
            .expect("a feed");
            let tracker =
                ah_agent_activity::ActivityTracker::new(ah_agent_activity::Observability::none());
            Self {
                feed,
                tracker,
                followed,
                native,
            }
        }

        fn line(&mut self, line: serde_json::Value) {
            let raw = line.to_string();
            self.feed.step(&mut self.tracker, |feed, now_ms| {
                feed.ledger.raw_line_signals(&raw, now_ms)
            });
        }

        /// A turn boundary as each recorder applies a hook's: the native one
        /// as a signal of the feed's step; the passthrough one to the record,
        /// then a step that hands the feed the boundary.
        fn hook(&mut self, signal: ah_agent_activity::Signal) {
            if self.native {
                self.feed.step(&mut self.tracker, |_, _| vec![signal]);
            } else {
                self.tracker.apply(signal.clone());
                self.feed.step(&mut self.tracker, |feed, _| {
                    feed.turn_boundary(&signal);
                    Vec::new()
                });
            }
        }

        /// The clock, `ahead_ms` past the session-state clock.
        fn tick_ahead(&mut self, ahead_ms: u64) {
            let now_ms = session_state_clock_ms() + ahead_ms;
            self.feed.step(&mut self.tracker, |_, _| {
                vec![ah_agent_activity::Signal::Tick { now_ms }]
            });
        }

        fn turn_end(&mut self) {
            self.hook(ah_agent_activity::Signal::Parked(
                ah_agent_activity::ParkKind::TurnEnded,
            ));
        }

        /// The watcher loop's tick: T0's check, every event applied.
        fn check(&mut self, drained: bool) {
            self.feed.step(&mut self.tracker, |feed, _| feed.observe_followed(drained));
        }

        /// Whether the classes the ledger alone reads are known: the two no
        /// line of these tests touches.
        fn known(&self) -> bool {
            let record = self.tracker.record();
            [&record.sub_agents, &record.schedules]
                .iter()
                .all(|class| matches!(class, ah_agent_activity::Observed::Known(_)))
        }
    }

    fn monitor_started(id: &str) -> [serde_json::Value; 2] {
        [
            serde_json::json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": "toolu_m", "name": "Monitor",
                 "input": {"command": "tail -f build.log"}}]}}),
            serde_json::json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "toolu_m", "content": "started"}]},
             "toolUseResult": {"taskId": id, "persistent": true}}),
        ]
    }

    fn task_stopped(id: &str) -> [serde_json::Value; 2] {
        [
            serde_json::json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": "toolu_s", "name": "TaskStop",
                 "input": {"task_id": id}}]}}),
            serde_json::json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "toolu_s", "content": "stopped"}]}}),
        ]
    }

    /// T10 with T9: input left queued at a turn end keeps an incomplete
    /// rebuild unobservable until the T9 bound counts it taken, which needs
    /// the turn end to reach what the feed watches on both recorders (review
    /// finding: the passthrough recorder's hooks did not).
    #[test]
    fn an_incomplete_rebuild_is_known_once_queued_input_counts_as_taken() {
        for native in [false, true] {
            let mut run = ContinuingRunner::new(native);
            run.followed.store(true, std::sync::atomic::Ordering::Relaxed);
            run.hook(ah_agent_activity::Signal::TurnStarted);
            run.line(serde_json::json!({
                "type": "queue-operation", "operation": "enqueue", "content": "and the docs"
            }));
            run.turn_end();
            run.check(true);
            assert!(
                !run.known(),
                "input is queued at the turn end (native: {native})"
            );
            run.tick_ahead(ah_agent_activity::QUEUED_INPUT_TAKEN_AFTER_STOP_MS * 2);
            run.check(true);
            assert!(
                run.known(),
                "the queued input counts as taken (T9) (native: {native}): {:?}",
                run.tracker.record()
            );
        }
    }

    /// T10: an incomplete rebuild is unobservable only until the followed
    /// transcript reaches a quiescent turn end, and known from there on. Not
    /// before T0 holds, nor while lines wait to be applied.
    #[test]
    fn an_incomplete_rebuild_is_known_from_a_quiescent_turn_end() {
        for native in [false, true] {
            incomplete_rebuild_known_from_a_quiescent_turn_end(native);
        }
    }

    fn incomplete_rebuild_known_from_a_quiescent_turn_end(native: bool) {
        let mut run = ContinuingRunner::new(native);
        run.hook(ah_agent_activity::Signal::TurnStarted);
        run.turn_end();
        run.check(true);
        assert!(!run.known(), "the watcher follows no transcript yet (T0)");

        run.followed.store(true, std::sync::atomic::Ordering::Relaxed);
        run.check(false);
        assert!(!run.known(), "lines are still waiting to be applied");

        run.hook(ah_agent_activity::Signal::TurnStarted);
        run.check(true);
        assert!(!run.known(), "the turn runs");

        run.turn_end();
        run.check(true);
        assert!(
            run.known(),
            "a turn end with nothing open makes the classes known: {:?}",
            run.tracker.record()
        );
        assert_eq!(
            run.tracker.record().sub_agents,
            ah_agent_activity::Observed::Known(Vec::new())
        );
        run.hook(ah_agent_activity::Signal::TurnStarted);
        run.check(true);
        assert!(run.known(), "and they stay known");
    }

    /// T10: a turn end with a task the ledger read still open leaves an
    /// incomplete rebuild unobservable; the next turn end after the task
    /// ends makes it known.
    #[test]
    fn an_incomplete_rebuild_stays_unknown_at_a_turn_end_with_a_task_open() {
        for native in [false, true] {
            incomplete_rebuild_unknown_with_a_task_open(native);
        }
    }

    fn incomplete_rebuild_unknown_with_a_task_open(native: bool) {
        let mut run = ContinuingRunner::new(native);
        run.followed.store(true, std::sync::atomic::Ordering::Relaxed);
        run.hook(ah_agent_activity::Signal::TurnStarted);
        monitor_started("bmon1").into_iter().for_each(|line| run.line(line));
        run.turn_end();
        run.check(true);
        assert!(!run.known(), "a Monitor runs at the turn end");

        run.hook(ah_agent_activity::Signal::TurnStarted);
        task_stopped("bmon1").into_iter().for_each(|line| run.line(line));
        run.check(true);
        assert!(!run.known(), "the turn runs");
        run.turn_end();
        run.check(true);
        assert!(
            run.known(),
            "the Monitor ended: this turn end is quiescent: {:?}",
            run.tracker.record()
        );
        assert_eq!(
            run.tracker.record().watchers,
            ah_agent_activity::Observed::Known(Vec::new())
        );
    }

    /// A hook boundary reaches the record of an agent without the state feed
    /// (codex, grok, ...): its turn ends and starts with the hooks.

    #[test]
    fn hook_boundary_moves_the_turn_without_a_state_feed() {
        let mut activity =
            ah_agent_activity::ActivityTracker::new(ah_agent_activity::Observability::all());
        assert!(apply_hook_boundary(None, &mut activity, false, 1_000).is_empty());
        assert_eq!(activity.record().turn, ah_agent_activity::Turn::Running);
        assert!(apply_hook_boundary(None, &mut activity, true, 2_000).is_empty());
        assert_eq!(activity.record().turn, ah_agent_activity::Turn::Ended);
    }

    /// The tick also keeps the record for an unplanned restart: a snapshot goes
    /// out with the first look, and again only when the record changed.
    #[test]
    fn checkpoint_look_keeps_the_snapshot_for_an_unplanned_restart() {
        let mut activity =
            ah_agent_activity::ActivityTracker::new(ah_agent_activity::Observability::all());
        let mut publisher = ah_agent_activity::CheckpointPublisher::new();
        let mut snapshots = ah_agent_activity::SnapshotPublisher::new();
        let snapshot_events = |events: &[SessionEvent]| {
            events
                .iter()
                .filter(|event| {
                    matches!(event, SessionEvent::SessionActivityObservation(o)
                        if o.name == ah_agent_activity::SNAPSHOT_EVENT.as_bytes())
                })
                .count()
        };
        activity.apply(ah_agent_activity::Signal::TurnStarted);
        let first = checkpoint_look(
            &mut activity,
            &mut publisher,
            &mut snapshots,
            "",
            ("", ah_agent_activity::PromptFrame::Bare),
            false,
            1_000,
        );
        assert_eq!(snapshot_events(&first), 1);
        let quiet = checkpoint_look(
            &mut activity,
            &mut publisher,
            &mut snapshots,
            "",
            ("", ah_agent_activity::PromptFrame::Bare),
            false,
            2_000,
        );
        assert_eq!(snapshot_events(&quiet), 0);
        activity.apply(ah_agent_activity::Signal::BackgroundStarted {
            pid: 7,
            command: "just serve".into(),
            cwd: None,
        });
        let changed = checkpoint_look(
            &mut activity,
            &mut publisher,
            &mut snapshots,
            "",
            ("", ah_agent_activity::PromptFrame::Bare),
            false,
            3_000,
        );
        assert_eq!(snapshot_events(&changed), 1);
    }

    /// The checkpoint tick reads a real terminal model's screen: the idle prompt
    /// opens the checkpoint once the turn has ended, a dialog over it does not,
    /// and a running turn never has its record overwritten by the screen.
    #[test]
    fn checkpoint_look_reads_the_terminal_screen() {
        let idle_prompt = "❯ ";
        let mut terminal = ah_recorder::TerminalState::new(10, 60);
        let payload = |events: Vec<SessionEvent>| -> Option<serde_json::Value> {
            events.into_iter().find_map(|event| match event {
                SessionEvent::SessionActivityObservation(o)
                    if o.name == ah_agent_activity::CHECKPOINT_EVENT.as_bytes() =>
                {
                    serde_json::from_slice(&o.payload).ok()
                }
                _ => None,
            })
        };
        let mut activity =
            ah_agent_activity::ActivityTracker::new(ah_agent_activity::Observability::all());
        let mut publisher = ah_agent_activity::CheckpointPublisher::new();
        let mut snapshots = ah_agent_activity::SnapshotPublisher::new();

        // A turn is running: the screen is not read, the turn blocks.
        activity.apply(ah_agent_activity::Signal::TurnStarted);
        terminal.process_data("● Working\r\n❯ \r\n".as_bytes());
        let running = payload(checkpoint_look(
            &mut activity,
            &mut publisher,
            &mut snapshots,
            &terminal.visible_text(),
            (idle_prompt, ah_agent_activity::PromptFrame::Bare),
            false,
            1_000,
        ))
        .unwrap();
        assert_eq!(
            running["blockers"],
            serde_json::json!(["turn_running", "unobservable:ui"])
        );

        // The turn ended and the prompt is showing: the checkpoint opens.
        activity.apply(ah_agent_activity::Signal::Parked(
            ah_agent_activity::ParkKind::TurnEnded,
        ));
        let open = payload(checkpoint_look(
            &mut activity,
            &mut publisher,
            &mut snapshots,
            &terminal.visible_text(),
            (idle_prompt, ah_agent_activity::PromptFrame::Bare),
            false,
            2_000,
        ))
        .unwrap();
        assert_eq!(open["safe"], true);
        assert_eq!(open["holds_since"], 2_000);

        // A trust dialog replaces the prompt: no longer a checkpoint.
        terminal
            .process_data("\x1b[2J\x1b[HTrust this folder?\r\n❯ 1. Yes\r\n  2. No\r\n".as_bytes());
        let dialog = payload(checkpoint_look(
            &mut activity,
            &mut publisher,
            &mut snapshots,
            &terminal.visible_text(),
            (idle_prompt, ah_agent_activity::PromptFrame::Bare),
            false,
            3_000,
        ))
        .unwrap();
        assert_eq!(dialog["safe"], false);
        assert_eq!(dialog["blockers"], serde_json::json!(["unobservable:ui"]));

        // A question the recognizer sees is a question.
        let question = payload(checkpoint_look(
            &mut activity,
            &mut publisher,
            &mut snapshots,
            &terminal.visible_text(),
            (idle_prompt, ah_agent_activity::PromptFrame::Bare),
            true,
            4_000,
        ))
        .unwrap();
        assert_eq!(question["blockers"], serde_json::json!(["question"]));
    }
}

#[cfg(test)]
mod deep_research_event_tests {
    use super::deep_research_event;
    use ah_rest_api_contract::{DeepResearchProvider, SessionEvent};

    /// A recorder IPC brief notification is recorded under the recording's
    /// own session id, with the provider, the blinded id and the completion
    /// time it carried; a recording with no session id refuses it.
    #[test]
    fn briefs_are_attributed_to_the_recordings_own_session() {
        let brief_id = "c".repeat(64);
        let event = deep_research_event(
            Some("ses-recorded"),
            DeepResearchProvider::ClaudeResearch,
            &brief_id,
            1_700_000_000,
        )
        .expect("an event for a recorded session");
        let SessionEvent::SessionDeepResearchCompleted(event) = event else {
            panic!("expected a deep-research event, got {event:?}");
        };
        assert_eq!(event.session_id, b"ses-recorded");
        assert_eq!(event.provider, DeepResearchProvider::ClaudeResearch);
        assert_eq!(event.brief_id, brief_id.as_bytes());
        assert_eq!(event.completed_at, b"2023-11-14T22:13:20Z");
        assert_eq!(event.timestamp, 1_700_000_000);

        for missing in [None, Some("")] {
            assert!(
                deep_research_event(missing, DeepResearchProvider::Other, &brief_id, 1).is_err(),
                "{missing:?}"
            );
        }
    }
}

/// The recorder's mapping of the proxy's held-sequence notices to the AHR
/// `ProxyOverloadHold` event (HD-AREQ6): each phase keeps its spelling, an
/// `ended` notice carries its `answered` outcome, and a `failed` notice (an
/// error that answered a request of a sequence that goes on) has no
/// outcome. A phase or an outcome a newer proxy adds is written as
/// `unknown`.
#[cfg(test)]
mod overload_hold_mapping_tests {
    use super::*;
    use ah_core::expected_events_client::{
        OverloadHoldData, overload_hold_outcomes, overload_hold_phases,
    };

    fn mapped(phase: u8, outcome: u8) -> (String, String) {
        let data = OverloadHoldData {
            sequence_id: b"seq".to_vec(),
            phase,
            outcome,
            transport: 0,
            handoffs: 1,
            sequence_started_at_ns: 1_000_000_000,
            sent_at_ns: 3_000_000_000,
            ..OverloadHoldData::default()
        };
        match session_event_from_overload_hold(&data) {
            SessionEvent::ProxyOverloadHold(event) => {
                assert_eq!(event.sequence_id, b"seq");
                assert_eq!(event.held_ms, 2_000);
                (
                    String::from_utf8(event.phase).expect("UTF-8"),
                    String::from_utf8(event.outcome).expect("UTF-8"),
                )
            }
            other => panic!("expected a ProxyOverloadHold event, got {other:?}"),
        }
    }

    #[test]
    fn each_notice_phase_maps_to_its_ahr_phase() {
        let pair = |phase: &str, outcome: &str| (phase.to_string(), outcome.to_string());
        assert_eq!(
            mapped(overload_hold_phases::HANDED_OFF, 0),
            pair("handed_off", "")
        );
        assert_eq!(mapped(overload_hold_phases::FAILED, 0), pair("failed", ""));
        assert_eq!(
            mapped(
                overload_hold_phases::ENDED,
                overload_hold_outcomes::ANSWERED
            ),
            pair("ended", "answered")
        );
        assert_eq!(
            mapped(overload_hold_phases::ENDED, 7),
            pair("ended", "unknown"),
            "an outcome a newer proxy adds"
        );
        assert_eq!(
            mapped(9, 0),
            pair("unknown", ""),
            "a phase a newer proxy adds"
        );
    }
}

/// The recorder's mapping of spend signals to session events (Spend
/// Circuit-Breakers M3, Deliverable 3): a soft-threshold signal becomes
/// `SessionEvent::SpendWarning` with the signal's fields, and the breaker-armed
/// signal becomes `SessionEvent::BudgetCircuitBreakerTripped` (M5).
#[cfg(test)]
mod spend_signal_tests {
    use super::*;
    use ah_core::expected_events_client::SpendSignalData;

    fn signal(kind: u8) -> SpendSignalData {
        SpendSignalData {
            session_id: b"ses-recorder".to_vec(),
            kind,
            scope: b"role:implementer".to_vec(),
            window: b"per_branch".to_vec(),
            unit: b"usd".to_vec(),
            limit: 300_000,
            spent: 240_000,
            soft_warn_percent: 80,
            hard_limit_percent: 100,
            recorded_at_ms: 1_800_000_000_999,
        }
    }

    #[test]
    fn a_soft_threshold_signal_maps_to_spend_warning() {
        match session_event_from_spend_signal(&signal(0)) {
            Some(SessionEvent::SpendWarning(event)) => {
                assert_eq!(event.scope, b"role:implementer".to_vec());
                assert_eq!(event.window, b"per_branch".to_vec());
                assert_eq!(event.unit, b"usd".to_vec());
                assert_eq!(event.limit, 300_000);
                assert_eq!(event.spent, 240_000);
                assert_eq!(event.soft_warn_percent, 80);
                assert_eq!(
                    event.timestamp, 1_800_000_000_999,
                    "a warning's timestamp is its millisecond signal time"
                );
            }
            other => panic!("expected SpendWarning, got {other:?}"),
        }
    }

    #[test]
    fn the_breaker_armed_signal_maps_to_budget_circuit_breaker_tripped() {
        let mut tripped = signal(1);
        tripped.spent = 300_400;
        match session_event_from_spend_signal(&tripped) {
            Some(SessionEvent::BudgetCircuitBreakerTripped(event)) => {
                let pause = event.budget_pause();
                assert_eq!(pause.scope, "role:implementer");
                assert_eq!(pause.window, "per_branch");
                assert_eq!(pause.unit, "usd");
                assert_eq!(pause.limit_value, 300_000);
                assert_eq!(pause.spent_value, 300_400);
                assert_eq!(pause.tripped_at_ms, 1_800_000_000_999);
                // A quarter of the cap above what was spent.
                assert_eq!(pause.suggested_top_up, 400 + 75_000);
                assert_eq!(event.hard_limit_percent, 100);
                assert_eq!(
                    event.timestamp, 1_800_000_000_999,
                    "a trip's timestamp is its millisecond trip time"
                );
            }
            other => panic!("expected BudgetCircuitBreakerTripped, got {other:?}"),
        }
    }

    #[test]
    fn a_refused_retry_writes_no_second_trip_for_the_same_ceiling() {
        let mut dedupe = BudgetTripDedupe::default();
        let trip = |limit: u64, at_ms: u64| {
            let mut tripped = signal(1);
            tripped.limit = limit;
            tripped.spent = 300_400;
            tripped.recorded_at_ms = at_ms;
            session_event_from_spend_signal(&tripped).expect("a trip event")
        };
        assert!(dedupe.admits(&trip(300_000, 1_800_000_000_999)));
        // The agent's retries are refused against the same ceiling.
        assert!(!dedupe.admits(&trip(300_000, 1_800_000_001_999)));
        assert!(!dedupe.admits(&trip(300_000, 1_800_000_060_000)));
        // An approval raised the ceiling: a trip of the raised one is new.
        assert!(dedupe.admits(&trip(400_000, 1_800_000_120_000)));
        // Warnings are never held back.
        assert!(dedupe.admits(&session_event_from_spend_signal(&signal(0)).expect("a warning")));
        assert!(dedupe.admits(&session_event_from_spend_signal(&signal(0)).expect("a warning")));
    }

    #[test]
    fn an_unknown_spend_signal_kind_writes_no_session_event() {
        assert!(session_event_from_spend_signal(&signal(7)).is_none());
    }
}
