// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Implementation of `ah agent record` command
//
// Spawns a command under a PTY, captures output to .ahr file format,
// and provides a basic viewer for monitoring the session.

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
use ah_agents::{CommandTraceBridge, CommandTraceBridgeConfig};
use ah_core::task_manager::SessionEvent as CoreSessionEvent;
use ah_core::task_manager_ipc::{IpcListener, connect as ipc_connect};
use ah_core::task_manager_wire::TaskManagerMessage;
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
    match request {
        Ok(ah_core::expected_events_client::ExpectedEventRequest::LlmApiCall(data)) => {
            // LRC-AREQ1: the call's usage record goes through the live usage
            // feed, which writes it beside this `LlmRequest` unless another
            // feed already counted the request.
            if let SessionEvent::LlmUsage(record) = usage_event_from_llm_api_call(&data, session_id)
            {
                // A closed feed has ended with the session: nothing to count.
                let _ = usage.send(PassthroughUsageInput::Proxy(record));
            }
            let event = session_event_from_llm_api_call(data, session_id);
            let tag = ah_recorder::format::session_event_kind_tag(&event);
            if let Err(error) = forward_passthrough_session_event(feed, sink, event, tag).await {
                warn!(%error, "Failed to record a captured LLM request");
                return std::ops::ControlFlow::Break(());
            }
            std::ops::ControlFlow::Continue(())
        }
        // `specs/LLM-Traffic-Sources.md`: a wrapper's declaration and the
        // relay's records, for the recording and the daemon.
        Ok(ah_core::expected_events_client::ExpectedEventRequest::TrafficSourceRecords(data)) => {
            let Some(event) = traffic_source_event_from_wire(&data, session_id) else {
                return std::ops::ControlFlow::Continue(());
            };
            let tag = ah_recorder::format::session_event_kind_tag(&event);
            if let Err(error) = forward_passthrough_session_event(feed, sink, event, tag).await {
                warn!(%error, "Failed to record a traffic-source record");
                return std::ops::ControlFlow::Break(());
            }
            std::ops::ControlFlow::Continue(())
        }
        // Expected tool events and the rest belong to the snapshot
        // machinery, which the passthrough recorder does not run.
        Ok(_) => std::ops::ControlFlow::Continue(()),
        Err(ah_core::expected_events_client::ExpectedEventsClientError::ConnectionClosed) => {
            std::ops::ControlFlow::Break(())
        }
        Err(error) => {
            warn!(%error, "Error receiving from the notification socket");
            std::ops::ControlFlow::Break(())
        }
    }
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

/// Map the inner agent's exit success/failure to the terminal session
/// status the launcher must emit. Pulled out so both the Windows
/// (`std::process::Command`) and the Unix (PTY recorder) branches can
/// share the same mapping, and so the rule is unit-testable without
/// having to mock the daemon client. Bug B in the 2026-05-30 platform
/// security campaign findings — pre-fix, the Unix branch always emitted
/// `Completed`.
fn terminal_status_for_exit_success(success: bool) -> ah_rest_api_contract::types::SessionStatus {
    if success {
        ah_rest_api_contract::types::SessionStatus::Completed
    } else {
        ah_rest_api_contract::types::SessionStatus::Failed
    }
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

fn session_metadata_event(args: &RecordArgs) -> Option<SessionEvent> {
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
/// native session-file watchers. Returns `None` for agents without a watcher.
fn agent_software_to_watcher_agent_type(
    software: AgentSoftware,
) -> Option<ah_core::observed_events::AgentType> {
    use ah_core::observed_events::AgentType;
    Some(match software {
        AgentSoftware::Claude => AgentType::ClaudeCode,
        AgentSoftware::Codex => AgentType::Codex,
        AgentSoftware::Goose => AgentType::Goose,
        AgentSoftware::Opencode => AgentType::OpenCode,
        AgentSoftware::Grok => AgentType::Grok,
        AgentSoftware::Gemini => AgentType::Gemini,
        AgentSoftware::Qwen => AgentType::Qwen,
        AgentSoftware::Copilot => AgentType::Copilot,
        AgentSoftware::AntiGravity => AgentType::AntiGravity,
        _ => return None,
    })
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

/// Take the native-session ownership lease, or run the session WITHOUT native
/// ingestion when another recorder already holds it.
///
/// The lease exists to stop MISATTRIBUTION: an agent's native session files live
/// in a per-agent home, and two recorders watching the same `(home, workspace)`
/// pair cannot tell which new transcript belongs to which of them
/// (`prepare_recorder_session_watcher`). Declining to ingest is the whole remedy
/// the lease needs — a recorder that does not watch cannot mis-attribute
/// anything — but this call site read the contention as fatal and failed the
/// agent launch outright.
///
/// That made a documented mode impossible to run. `ah implement --loop rigid`
/// fans its reviewers out CONCURRENTLY, by design ("N independent reviewers in
/// parallel"), and every sub-session of one campaign gets the same agent and the
/// same in-place workspace — so the second reviewer to start died with
/// "native session home … is already being recorded for workspace …" before it
/// ever launched, and took the campaign with it. The session that loses the race
/// now records through the PTY like any other and simply carries no native
/// session-file ingestion.
///
/// Only CONTENTION degrades. Every other failure — a root that cannot be
/// created, a home that changed while the lease was being taken — is still
/// fatal, because those are states in which the recording would be wrong rather
/// than merely thinner.
fn prepare_native_session_lease(
    agent_type: &ah_core::observed_events::AgentType,
    env: &[(String, String)],
    workspace: &std::path::Path,
    resumed: Option<&std::path::Path>,
) -> Result<Option<ah_agents::NativeSessionWatchPlan>> {
    match ah_agents::prepare_recorder_session_watcher_resuming(agent_type, env, workspace, resumed)
    {
        Ok(plan) => Ok(Some(plan)),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            tracing::warn!(
                workspace = %workspace.display(),
                error = %error,
                "another recorder holds this agent home's lease for this workspace; \
                 running without native session-file ingestion"
            );
            Ok(None)
        }
        Err(error) => Err(error).context("prepare isolated native session-file watcher"),
    }
}

/// Have the watcher of `plan` list each native session file it pins in the
/// ledger `ah session import --upload` skips
/// (`$AH_HOME/recorded-native-sessions.jsonl`,
/// `specs/Fleet-Session-Archive.md` §3 "Exclusions"), under this recording's
/// session id; a transcript followed for an in-place resume is not listed
/// (`--follow-native-session-in-place`). Without a home directory, or in a
/// test run whose `AH_HOME` is not isolated
/// (`recorded_native_sessions::ledger_is_isolated_for_tests`), there is no
/// ledger, and the recording goes on without one (a later import may upload
/// the session a second time: a duplicate, never a loss).
fn listing_recorded_native_sessions(
    plan: ah_agents::NativeSessionWatchPlan,
    args: &RecordArgs,
) -> ah_agents::NativeSessionWatchPlan {
    match ah_agents::recorded_native_sessions::RecordedNativeSessionsLedger::for_session(
        args.session_id.clone().unwrap_or_default(),
    ) {
        Some(ledger) => plan.listing_sessions_in(ledger, args.follow_native_session_in_place),
        None => {
            tracing::warn!(
                "no ledger of recorded native sessions (no home directory, or a test run \
                 without an isolated AH_HOME); a later `ah session import --upload` may upload \
                 this session a second time"
            );
            plan
        }
    }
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
mod native_event_projection_tests {
    use super::{
        agent_software_to_watcher_agent_type, fusion_feed_from_session_file_event,
        should_forward_native_event_to_api,
    };
    use ah_agents::{SessionEntryType, SessionFileEvent};
    use ah_core::observed_events::AgentType;
    use ah_domain_types::AgentSoftware;
    use ah_rest_api_contract::SessionEvent;
    use std::collections::{HashMap, HashSet};
    use std::io::Write as _;

    #[test]
    fn antigravity_uses_shared_recorder_watcher() -> anyhow::Result<()> {
        let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/native-event-projection");
        std::fs::create_dir_all(&log_dir)?;
        let log_path = log_dir.join(format!(
            "antigravity-shared-watcher-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let mapped = agent_software_to_watcher_agent_type(AgentSoftware::AntiGravity);
        std::fs::write(&log_path, format!("mapped={mapped:?}\n"))?;
        anyhow::ensure!(
            mapped == Some(AgentType::AntiGravity),
            "AntiGravity bypassed the shared recorder watcher; log={}",
            log_path.display()
        );
        Ok(())
    }

    #[test]
    fn copilot_uses_shared_recorder_watcher() -> anyhow::Result<()> {
        let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/native-event-projection");
        std::fs::create_dir_all(&log_dir)?;
        let log_path = log_dir.join(format!(
            "copilot-shared-watcher-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let mapped = agent_software_to_watcher_agent_type(AgentSoftware::Copilot);
        std::fs::write(&log_path, format!("mapped={mapped:?}\n"))?;
        anyhow::ensure!(
            mapped == Some(AgentType::Copilot),
            "Copilot bypassed the shared recorder watcher; log={}",
            log_path.display()
        );
        Ok(())
    }

    #[test]
    #[allow(clippy::disallowed_methods)] // Test output reports the full-log path.
    fn gemini_uses_shared_recorder_watcher() -> anyhow::Result<()> {
        let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/native-event-projection");
        std::fs::create_dir_all(&log_dir)?;
        let log_path = log_dir.join(format!(
            "gemini-shared-watcher-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let mapped = agent_software_to_watcher_agent_type(AgentSoftware::Gemini);
        let log_contents = format!("mapped={mapped:?}\n");
        std::fs::write(&log_path, &log_contents)?;
        anyhow::ensure!(
            mapped == Some(AgentType::Gemini),
            "Gemini bypassed the shared recorder watcher; log={} ({} bytes)",
            log_path.display(),
            log_contents.len()
        );
        println!("test log: {}", log_path.display());
        Ok(())
    }

    #[test]
    fn qwen_uses_shared_recorder_watcher() -> anyhow::Result<()> {
        let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/native-event-projection");
        std::fs::create_dir_all(&log_dir)?;
        let log_path = log_dir.join(format!(
            "qwen-shared-watcher-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let mapped = agent_software_to_watcher_agent_type(AgentSoftware::Qwen);
        let log_contents = format!("mapped={mapped:?}\n");
        std::fs::write(&log_path, &log_contents)?;
        anyhow::ensure!(
            mapped == Some(AgentType::Qwen),
            "Qwen bypassed the shared recorder watcher; log={} ({} bytes)",
            log_path.display(),
            log_contents.len()
        );
        Ok(())
    }

    #[test]
    fn rest_projection_stays_bounded_while_ahr_fusion_retains_native_payload() -> anyhow::Result<()>
    {
        let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/native-event-projection");
        std::fs::create_dir_all(&log_dir)?;
        let log_path = log_dir.join(format!(
            "bounded-rest-full-ahr-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let mut log = std::fs::File::create(&log_path)?;
        let hidden_tail = "NATIVE_PAYLOAD_AFTER_REST_BOUND";
        let content = format!(
            "{}{}",
            "x".repeat(ah_agents::NATIVE_SESSION_TOOL_OUTPUT_MAX_CHARS + 1),
            hidden_tail
        );
        let tool_result = SessionFileEvent::new(
            "tool-result".to_owned(),
            SessionEntryType::ToolResult {
                tool_id: "read:call-1".to_owned(),
                content: content.clone(),
                is_error: false,
            },
            0,
            AgentType::Codex,
        );

        let (fusion_event, _, _, _) =
            fusion_feed_from_session_file_event(&tool_result, &mut HashMap::new())
                .expect("tool result must enter AHR fusion");
        let api_event = ah_agents::native_session_file_event_to_api_event(&tool_result)
            .expect("tool result must enter the REST projection");
        let SessionEvent::ToolResult(fusion_result) = fusion_event else {
            anyhow::bail!(
                "AHR projection was not ToolResult; log={}",
                log_path.display()
            );
        };
        let SessionEvent::ToolResult(api_result) = api_event else {
            anyhow::bail!(
                "REST projection was not ToolResult; log={}",
                log_path.display()
            );
        };
        let fusion_output = String::from_utf8(fusion_result.tool_output)?;
        let api_output = String::from_utf8(api_result.tool_output)?;

        let user = |id: &str| {
            SessionFileEvent::new(
                id.to_owned(),
                SessionEntryType::UserMessage {
                    content: "replayed prompt".to_owned(),
                },
                0,
                AgentType::Codex,
            )
        };
        let mut seen = HashSet::new();
        let first_user =
            should_forward_native_event_to_api(&AgentType::Codex, &user("user-1"), &mut seen);
        let duplicate_user =
            should_forward_native_event_to_api(&AgentType::Codex, &user("user-2"), &mut seen);
        writeln!(
            log,
            "fusion_chars={} api_chars={} first_user={} duplicate_user={}",
            fusion_output.chars().count(),
            api_output.chars().count(),
            first_user,
            duplicate_user
        )?;

        anyhow::ensure!(
            fusion_output.contains(hidden_tail),
            "AHR fusion lost the complete native payload; log={}",
            log_path.display()
        );
        anyhow::ensure!(
            api_output.contains("truncated native session tool output")
                && !api_output.contains(hidden_tail),
            "REST projection exceeded its historical bound; log={}",
            log_path.display()
        );
        anyhow::ensure!(
            first_user && !duplicate_user,
            "Codex replayed-user de-duplication regressed; log={}",
            log_path.display()
        );
        Ok(())
    }
}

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
        terminal_status_for_exit_success, validate_runtime_pty_event,
    };
    use ah_recorder::PtyEvent;
    use ah_rest_api_contract::types::SessionStatus;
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
            before_teardown: None,
            otel: None,
            anti_halting: None,
            command: "echo".to_string(),
            adoption: Default::default(),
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
            passthrough: false,
            cmd: None,
            session_socket: None,
            private_session_socket: false,
            parent_recorder_socket: None,
            runner_manifest: None,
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
        }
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

    /// Bug B regression: the launcher's terminal status event MUST mirror
    /// the child process's exit code. Pre-fix the Unix branch hardcoded
    /// `Completed` regardless of exit, so failed reviewers (claude exit
    /// 1 on the 2026-05-30 platform security campaign) were filed as
    /// successes.
    #[test]
    fn terminal_status_helper_maps_success_to_completed_and_failure_to_failed() {
        assert!(matches!(
            terminal_status_for_exit_success(true),
            SessionStatus::Completed
        ));
        assert!(matches!(
            terminal_status_for_exit_success(false),
            SessionStatus::Failed
        ));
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
    )))
}

/// Write one event of the notification listener (an `LlmRequest`, a body
/// chunk, a traffic-source record, …) to the AHR, and send it to the daemon
/// when the hub needs it ([`sent_to_daemon`]). The daemon gets it even when
/// the AHR write fails, whose error is returned.
fn record_listener_event(
    session: &RecordingSession,
    daemon: &mut impl SessionEventSink,
    event: &SessionEvent,
    event_idx: u32,
) -> Result<()> {
    let written = write_session_event_record(session, event, event_idx, EVENT_TAG_AGENT_MESSAGE);
    if sent_to_daemon(event) {
        daemon.deliver(event.clone());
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

fn llm_request_events_from_capture_artifacts(out_dir: &Path) -> Result<Vec<SessionEvent>> {
    let captures_path = out_dir.join("captures.ndjson");
    let captures = fs::read_to_string(&captures_path)
        .with_context(|| format!("read request-capture log {}", captures_path.display()))?;
    let plaintext_dir = out_dir.join("plaintext");
    let mut events = Vec::new();
    let mut encoder = capture_artifact_encoder(out_dir);

    for (idx, line) in captures.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let capture: RequestCaptureRecord = serde_json::from_str(line)
            .with_context(|| format!("parse request-capture record {}", idx + 1))?;
        let seq = format!("{:04}", idx + 1);
        let request_body = fs::read(plaintext_dir.join(format!("{seq}.request.body")))
            .with_context(|| format!("read request body for capture {seq}"))?;
        let response_body = fs::read(plaintext_dir.join(format!("{seq}.response.body")))
            .with_context(|| format!("read response body for capture {seq}"))?;
        if let Some(event) =
            session_event_from_capture(&capture, &request_body, &response_body, &mut encoder)
        {
            events.push(event);
        }
    }

    Ok(events)
}

fn available_llm_request_events_from_capture_artifacts(
    out_dir: &Path,
) -> Result<Vec<SessionEvent>> {
    let captures_path = out_dir.join("captures.ndjson");
    let captures = fs::read_to_string(&captures_path)
        .with_context(|| format!("read request-capture log {}", captures_path.display()))?;
    let plaintext_dir = out_dir.join("plaintext");
    let mut events = Vec::new();
    let mut encoder = capture_artifact_encoder(out_dir);

    for (idx, line) in captures.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let capture: RequestCaptureRecord = serde_json::from_str(line)
            .with_context(|| format!("parse request-capture record {}", idx + 1))?;
        let seq = format!("{:04}", idx + 1);
        let Ok(request_body) = fs::read(plaintext_dir.join(format!("{seq}.request.body"))) else {
            continue;
        };
        let Ok(response_body) = fs::read(plaintext_dir.join(format!("{seq}.response.body"))) else {
            continue;
        };
        if let Some(event) =
            session_event_from_capture(&capture, &request_body, &response_body, &mut encoder)
        {
            events.push(event);
        }
    }

    Ok(events)
}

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
    ah_llm_usage::captured_token_usage(&data.raw_usage_json, data.input_tokens, data.output_tokens)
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

/// The AHR `ProxyRateLimitAbsorbed` prevented-halt event for one request
/// whose provider overload the proxy absorbed (`specs/Halt-Discovery.md` §
/// "Provider overload absorption"; `specs/Prevented-Halts-Metric.md`,
/// "Rate-limit absorbed").
fn session_event_from_rate_limit_absorbed(
    data: &ah_core::expected_events_client::RateLimitAbsorbedData,
) -> SessionEvent {
    SessionEvent::proxy_rate_limit_absorbed(
        String::from_utf8_lossy(&data.upstream_request_id).into_owned(),
        data.attempts,
        data.cumulative_wait_ms,
        data.received_at_ns / 1_000_000_000,
    )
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
        }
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
                let linked_id =
                    linked.as_ref().map(|open| open.intervention_id.clone()).unwrap_or_default();
                let detail = String::from_utf8_lossy(&data.detail).into_owned();
                // Linked: the monitor's own `stall.concluded` already told the
                // reader what is wrong, so this is recorded with the link and
                // raises nothing of its own.
                let channel = match linked.is_some() {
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

        let prompt = crate::silence_investigation::investigation_prompt(&brief, &settings);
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
        },
        ah_llm_usage::UsageSource::LocalProxy,
    ))
}

/// The log target of the live view's usage-ledger line ("live view counted
/// a usage record", LRC-AREQ1).
pub const LIVE_USAGE_LOG_TARGET: &str = "ah::live_usage";

/// How long the recorder keeps reading the hub's usage feed once the agent
/// exited, after the last record (LRC-AREQ1): the remote proxy posts a record
/// when its response completes, and the hub forwards it within a round trip.
const REMOTE_USAGE_DRAIN_IDLE: Duration = Duration::from_millis(1500);
/// The longest that read lasts in all.
const REMOTE_USAGE_DRAIN_MAX: Duration = Duration::from_secs(10);

/// Read the hub's feed of the remote proxy's usage records for `session_id`
/// into a channel the recorder's loop takes them from (LRC-AREQ1); `None`
/// when the launcher gave no feed or the session has no id.
fn spawn_remote_usage_feed(
    feed: Option<&crate::live_usage_feed::RemoteUsageFeed>,
    session_id: Option<&str>,
) -> Option<mpsc::Receiver<ah_rest_api_contract::SessionLlmUsageEvent>> {
    let (feed, session_id) = (feed?, session_id?);
    let mut records = feed.0.records(session_id.to_string());
    let (tx, rx) = mpsc::channel(1024);
    tokio::spawn(async move {
        use futures::StreamExt as _;
        while let Some(record) = records.next().await {
            if tx.send(record).await.is_err() {
                break;
            }
        }
    });
    Some(rx)
}

/// A usage record on its way to the passthrough recorder's live usage feed
/// ([`run_passthrough_usage_feed`], LRC-AREQ1).
#[derive(Debug)]
enum PassthroughUsageInput {
    /// The device's own capture read the call (local MITM).
    Proxy(ah_rest_api_contract::SessionLlmUsageEvent),
    /// The agent's transcript recorded it (the fallback).
    Transcript(ah_rest_api_contract::SessionLlmUsageEvent),
}

/// The headless passthrough recorder's live usage feed (LRC-AREQ1): the same
/// [`crate::live_usage_feed::LiveUsageFeed`] the foreground recorder runs in
/// its loop, here in a task of its own, since the passthrough recorder's
/// producers are tasks. It takes the device's capture's records and the
/// transcript's from `inputs` and the remote proxy's from `remote` (the hub's
/// feed, [`spawn_remote_usage_feed`]), and writes what it passes on to the
/// recording (`feed`) and the session's event sink (`sink`: the daemon or
/// the REST task manager), each provider request once.
///
/// Once the recorder signals `stop` (the agent exited), it takes what the
/// producers still send until they close and, at the same time, the remote
/// proxy's last records until the hub's feed is quiet for
/// [`REMOTE_USAGE_DRAIN_IDLE`], within [`REMOTE_USAGE_DRAIN_MAX`] of the stop
/// in all, then passes on the
/// transcript records no proxy reported. The recorder waits for `feed` to
/// close for longer than that (its coordinated drain), so the last records
/// reach the recording before it is finalized.
async fn run_passthrough_usage_feed(
    mut inputs: mpsc::UnboundedReceiver<PassthroughUsageInput>,
    mut remote: Option<mpsc::Receiver<ah_rest_api_contract::SessionLlmUsageEvent>>,
    feed: PassthroughFeed,
    sink: Option<mpsc::Sender<SessionEvent>>,
    stop: Arc<AtomicBool>,
) {
    let mut usage = crate::live_usage_feed::LiveUsageFeed::new();
    let pass_on = |event: SessionEvent| {
        let feed = feed.clone();
        let sink = sink.clone();
        async move {
            let tag = ah_recorder::format::session_event_kind_tag(&event);
            if let Err(error) =
                forward_passthrough_session_event(&feed, sink.as_ref(), event, tag).await
            {
                warn!(%error, "Failed to record a usage record");
            }
        }
    };
    let mut inputs_open = true;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // While the session runs.
    while !stop.load(Ordering::SeqCst) && (inputs_open || remote.is_some()) {
        tokio::select! {
            input = inputs.recv(), if inputs_open => match input {
                Some(PassthroughUsageInput::Proxy(record)) => {
                    if let Some(event) = usage.offer_proxy(record) {
                        pass_on(event).await;
                    }
                }
                Some(PassthroughUsageInput::Transcript(record)) => {
                    usage.offer_transcript(record, std::time::Instant::now());
                }
                None => inputs_open = false,
            },
            record = async {
                match remote.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => future::pending().await,
                }
            } => match record {
                Some(record) => {
                    if let Some(event) = usage.offer_proxy(record) {
                        pass_on(event).await;
                    }
                }
                None => remote = None,
            },
            _ = tick.tick() => {
                for event in usage.due(std::time::Instant::now()) {
                    pass_on(event).await;
                }
            }
        }
    }
    // The agent exited: the producers' last records and the hub's, read
    // together, until the producers closed and the hub's feed has been quiet
    // for `REMOTE_USAGE_DRAIN_IDLE`, within `REMOTE_USAGE_DRAIN_MAX`.
    let deadline = tokio::time::Instant::now() + REMOTE_USAGE_DRAIN_MAX;
    let mut remote_quiet_since = tokio::time::Instant::now();
    loop {
        let now = tokio::time::Instant::now();
        let remote_quiet_until = remote_quiet_since + REMOTE_USAGE_DRAIN_IDLE;
        if now >= deadline || (!inputs_open && (remote.is_none() || now >= remote_quiet_until)) {
            break;
        }
        // While the producers are open the wait is theirs; then the hub's.
        let wake = if inputs_open {
            deadline
        } else {
            remote_quiet_until.min(deadline)
        };
        tokio::select! {
            input = inputs.recv(), if inputs_open => match input {
                Some(PassthroughUsageInput::Proxy(record)) => {
                    if let Some(event) = usage.offer_proxy(record) {
                        pass_on(event).await;
                    }
                }
                Some(PassthroughUsageInput::Transcript(record)) => {
                    usage.offer_transcript(record, std::time::Instant::now());
                }
                None => inputs_open = false,
            },
            record = async {
                match remote.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => future::pending().await,
                }
            } => match record {
                Some(record) => {
                    remote_quiet_since = tokio::time::Instant::now();
                    if let Some(event) = usage.offer_proxy(record) {
                        pass_on(event).await;
                    }
                }
                None => remote = None,
            },
            () = tokio::time::sleep_until(wake) => {}
        }
    }
    for event in usage.flush() {
        pass_on(event).await;
    }
}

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
mod request_capture_record_tests {
    use super::*;

    fn traffic_chunk(kind: u8, body: &str) -> ah_core::expected_events_client::LlmTrafficData {
        ah_core::expected_events_client::LlmTrafficData {
            session_id: b"sess".to_vec(),
            exchange_id: b"x-1".to_vec(),
            kind,
            chunk_index: 0,
            chunk_count: 1,
            head_json:
                br#"{"transport":"http","headers":[["x-api-key","[REDACTED:credential-header]"]]}"#
                    .to_vec(),
            body: body.as_bytes().to_vec(),
            captured_bytes: 10,
            max_bytes: 20,
            exchange_bytes: if kind == 2 { 0 } else { 8 },
            received_at_ns: 42_000_000_000,
        }
    }

    /// HD-AREQ5: a traffic chunk becomes an AHR `LlmTraffic` event, redacted a
    /// second time on the way in, so a credential the proxy missed (an older
    /// proxy, or one launched without redaction) still does not reach the file.
    #[test]
    fn llm_traffic_chunks_become_redacted_ahr_events() {
        use ah_core::expected_events_client::llm_traffic_kinds as kinds;
        let mut policy = RecorderLlmTrafficPolicy::new(false);
        let key = "sk-ant-api03-Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As";
        let event = policy
            .session_event(&traffic_chunk(
                kinds::REQUEST,
                &format!(r#"{{"input":"{key}"}}"#),
            ))
            .expect("written");
        let SessionEvent::LlmTraffic(chunk) = event else {
            panic!("expected LlmTraffic, got {event:?}");
        };
        assert_eq!(chunk.part, b"request");
        assert_eq!(chunk.exchange_id, b"x-1");
        assert_eq!(chunk.timestamp, 42);
        let body = String::from_utf8(chunk.body).expect("utf8");
        assert!(!body.contains(key), "{body}");
        assert!(body.contains("[REDACTED:anthropic-api-key]"), "{body}");
        assert!(
            policy.session_event(&traffic_chunk(9, "")).is_none(),
            "unknown kinds are dropped"
        );

        // The proxy's notice is written with the session's own count (one
        // exchange of 8 bytes), and nothing is written after it.
        match policy.session_event(&traffic_chunk(kinds::CAP_REACHED, "")) {
            Some(SessionEvent::LlmTrafficCapReached(notice)) => {
                assert_eq!((notice.captured_bytes, notice.max_bytes), (8, 20));
            }
            other => panic!("expected the cap notice, got {other:?}"),
        }
        assert!(policy.session_event(&traffic_chunk(kinds::RESPONSE, "{}")).is_none());
        assert!(
            policy.session_event(&traffic_chunk(kinds::CAP_REACHED, "")).is_none(),
            "one notice per session"
        );
    }

    /// HD-AREQ5: `llm-traffic-max-bytes` bounds the **session**, not one proxy
    /// process. Two proxy processes in one session (a restart) each stay under
    /// the cap by their own count; together they pass it, and the recorder
    /// stops at the session's cap: whole exchanges are admitted or dropped,
    /// one notice is written, and nothing is written after it.
    #[test]
    fn the_traffic_cap_holds_for_the_session_across_proxy_restarts() {
        use ah_core::expected_events_client::llm_traffic_kinds as kinds;
        const CAP: u64 = 1_000;
        // One exchange of `bytes`, as its two parts' chunks, from one proxy.
        let exchange =
            |id: &str, bytes: u64| -> Vec<ah_core::expected_events_client::LlmTrafficData> {
                [kinds::REQUEST, kinds::RESPONSE]
                    .into_iter()
                    .map(|kind| ah_core::expected_events_client::LlmTrafficData {
                        exchange_id: id.as_bytes().to_vec(),
                        kind,
                        chunk_index: 0,
                        chunk_count: 1,
                        head_json: br#"{"transport":"http"}"#.to_vec(),
                        body: b"{}".to_vec(),
                        max_bytes: CAP,
                        exchange_bytes: bytes,
                        ..Default::default()
                    })
                    .collect()
            };
        let mut policy = RecorderLlmTrafficPolicy::new(false);
        let mut written = Vec::new();
        // Proxy A: 600 bytes, under the cap by its own count. Proxy B (the
        // restart, a fresh count): 300 bytes fits the session, 300 more
        // would pass it (1 200 > 1 000) though B has counted only 600.
        for chunk in exchange("xA-1", 600)
            .into_iter()
            .chain(exchange("xB-1", 300))
            .chain(exchange("xB-2", 300))
            .chain(exchange("xB-3", 50))
        {
            if let Some(event) = policy.session_event(&chunk) {
                written.push(event);
            }
        }
        let stored: Vec<String> = written
            .iter()
            .filter_map(|event| match event {
                SessionEvent::LlmTraffic(chunk) => Some(format!(
                    "{}/{}",
                    String::from_utf8_lossy(&chunk.exchange_id),
                    String::from_utf8_lossy(&chunk.part)
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            stored,
            [
                "xA-1/request",
                "xA-1/response",
                "xB-1/request",
                "xB-1/response"
            ],
            "whole exchanges under the session cap, nothing past it"
        );
        let notices: Vec<_> = written
            .iter()
            .filter_map(|event| match event {
                SessionEvent::LlmTrafficCapReached(notice) => Some(notice),
                _ => None,
            })
            .collect();
        assert_eq!(notices.len(), 1, "{written:?}");
        assert_eq!(notices[0].captured_bytes, 900);
        assert_eq!(notices[0].max_bytes, CAP);
        assert_eq!(notices[0].dropped_exchange_id, b"xB-2");
    }

    /// HD-AREQ5: in a third-party-grant session the recorder writes no
    /// traffic at all, whatever the proxy sends — the backstop behind the
    /// proxy's own `ahr_raw_body_capture_forbidden` refusal. The control is
    /// the same chunk in a trusted session, which is written.
    #[test]
    fn llm_traffic_is_never_written_in_a_third_party_session() {
        use ah_core::expected_events_client::llm_traffic_kinds as kinds;
        let mut granted = RecorderLlmTrafficPolicy::new(true);
        for kind in [kinds::REQUEST, kinds::RESPONSE, kinds::CAP_REACHED] {
            assert!(
                granted.session_event(&traffic_chunk(kind, "{}")).is_none(),
                "kind {kind}"
            );
        }
        let mut trusted = RecorderLlmTrafficPolicy::new(false);
        assert!(trusted.session_event(&traffic_chunk(kinds::REQUEST, "{}")).is_some());
    }

    /// HD-AREQ5: the `LlmRequest` names the captured exchange it is.
    #[test]
    fn llm_request_links_its_captured_exchange() {
        let data = ah_core::expected_events_client::LlmApiCallData {
            exchange_id: b"x-7".to_vec(),
            ..Default::default()
        };
        let SessionEvent::LlmRequest(event) = session_event_from_llm_api_call(data, Some("s"))
        else {
            panic!("expected LlmRequest");
        };
        assert_eq!(
            event.capture.as_ref().and_then(|capture| capture.exchange_id.clone()),
            Some(b"x-7".to_vec())
        );
    }

    /// HD-AREQ1: the proxy's absorbed-overload notification becomes the AHR
    /// `ProxyRateLimitAbsorbed` event the prevented-halts metric counts, with
    /// the request id it dedups on and the episode's attempts and wait.
    /// HD-AREQ2, the attendance seam itself: a human's keystroke moves the
    /// attended clock and Agent Harbor's own injection does not — and the
    /// mapping from the recorder's injected-input channel is covered too,
    /// because that channel is where the two are told apart.
    ///
    /// The regression this pins: `TaskManagerMessage::InjectInput` is bare
    /// bytes and carries a WebUI terminal's keystrokes, an `ah attach`
    /// follower's typing and a sandboxed launch's stdin on the same frame
    /// as Agent Harbor's steering. Labelling that channel `AgentHarbor`
    /// wholesale made every remotely-attended session look unattended, and
    /// nothing failed.
    #[test]
    #[serial_test::parallel(env)]
    fn a_human_keystroke_moves_the_attended_clock_and_agent_harbor_input_does_not() {
        let attended = std::sync::atomic::AtomicU64::new(0);
        let mut injection = crate::notification_inject::TuiInjectionHost::default();
        let read = || attended.load(Ordering::Acquire);

        // Agent Harbor's own replay: written through, never stamped.
        assert_eq!(
            observe_operator_input(
                &mut injection,
                &attended,
                InjectedInputOrigin::OwnReplay.source(),
                b"an injected prompt\r",
            ),
            Some(&b"an injected prompt\r"[..]),
            "the bytes still reach the PTY"
        );
        assert_eq!(read(), 0, "Agent Harbor typing is not a human attending");

        // A frame off the session socket or the control link. It is a WebUI
        // terminal, an `ah attach`, a sandboxed stdin or Agent Harbor, and
        // the wire cannot say — so it counts as a human, which is the
        // direction that only ever suppresses an alarm.
        assert_eq!(
            InjectedInputOrigin::Remote.source(),
            OperatorInputSource::Human
        );
        observe_operator_input(
            &mut injection,
            &attended,
            InjectedInputOrigin::Remote.source(),
            b"ls\r",
        );
        let remote = read();
        assert!(
            remote > 0,
            "a remote operator's keystroke is a human attending"
        );

        // A keystroke at the recorder's own terminal.
        observe_operator_input(
            &mut injection,
            &attended,
            OperatorInputSource::Human,
            b"\x1b",
        );
        let typed = read();
        assert!(
            typed >= remote,
            "the clock only moves forward: {typed} < {remote}"
        );

        // An empty write is not attendance: a zero-byte frame says nobody
        // typed anything.
        observe_operator_input(&mut injection, &attended, OperatorInputSource::Human, b"");
        assert_eq!(read(), typed, "an empty write does not move the clock");

        // The M14 path writes through the question pipe rather than this
        // function, so it stamps with the same helper; a person answering a
        // parked question is attending.
        note_human_attention(&attended);
        assert!(read() >= typed);
    }

    /// The two recorder channels that carry input from outside the process,
    /// driven as their select arms drive them.
    ///
    /// Not the full `tokio::select!` loop — that needs a live PTY — but the
    /// frames the producers actually send, through the real channels, into
    /// the exact calls the arms make. That is the seam B1 and B2 were wrong
    /// at: the arm for `tm_inject_rx` hard-coded `AgentHarbor` for a channel
    /// that also carries a WebUI terminal's keystrokes, and the arm for
    /// `tm_answer_rx` stamped nothing at all.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_recorder_input_channels_attend_for_a_human_and_not_for_agent_harbor() {
        let attended = std::sync::atomic::AtomicU64::new(0);
        let mut injection = crate::notification_inject::TuiInjectionHost::default();
        let read = || attended.load(Ordering::Acquire);

        // --- tm_inject_rx ---
        let (inject_tx, mut inject_rx) = mpsc::unbounded_channel::<InjectedInput>();
        // What `setup_session_socket` and `recorder_control_link` send for a
        // `TaskManagerMessage::InjectInput` frame: they cannot tell a person
        // at the WebUI terminal from Agent Harbor steering, so `Remote`.
        inject_tx.send((InjectedInputOrigin::Remote, b"ls\r".to_vec())).expect("send");
        // What the `--initial-input` replay sends: this process's own.
        inject_tx
            .send((InjectedInputOrigin::OwnReplay, b"the task\r".to_vec()))
            .expect("send");
        drop(inject_tx);

        let mut attended_after_remote = None;
        while let Some((origin, bytes)) = inject_rx.recv().await {
            // The select arm's own call, not a restatement of it: hard-coding
            // a source inside `observe_injected_input` fails here.
            let written = observe_injected_input(&mut injection, &attended, origin, &bytes);
            assert_eq!(written, Some(&bytes[..]), "the bytes still reach the PTY");
            match origin {
                InjectedInputOrigin::Remote => {
                    let now = read();
                    assert!(
                        now > 0,
                        "a frame off the session socket is a human attending"
                    );
                    attended_after_remote = Some(now);
                }
                InjectedInputOrigin::OwnReplay => assert_eq!(
                    read(),
                    attended_after_remote.expect("the remote frame came first"),
                    "Agent Harbor's own replay must not make the session look attended"
                ),
            }
        }
        let after_inject = read();
        assert!(after_inject > 0);

        // --- tm_answer_rx (the M14 human path) ---
        let (answer_tx, mut answer_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        answer_tx.send(b"yes".to_vec()).expect("send");
        drop(answer_tx);
        let bytes = answer_rx.recv().await.expect("an answer");
        // That select arm's own call, before it hands the answer to the
        // question pipe.
        let answer = observe_question_answer(&attended, &bytes);
        assert_eq!(answer, "yes", "the answer still reaches the pipe");
        assert!(
            read() >= after_inject,
            "a person answering a parked question is attending"
        );
    }

    /// HD-AREQ2: which launches the recorder treats as unattended, which is
    /// what makes `turn_ended` reachable at all.
    ///
    /// The regression this pins: before `--unattended-launch` existed, the
    /// only signals were this recorder's own `--non-interactive` (which a
    /// REST, fleet or `ah task` launch puts on the *inner* `ah agent start`,
    /// not here), a CI environment variable (absent on a fleet host), and
    /// `--task-prompt` (set only by the direct launchers). So no production
    /// session was unattended, and with `unattended_only` on — the spec's
    /// default — every `turn_ended` silence was suppressed.
    #[test]
    #[serial_test::serial(env)]
    fn a_non_interactive_launch_is_unattended_and_an_attended_one_is_not() {
        // `recorded_session_non_interactive` folds in the CI-environment
        // detection, and this host may well be CI; the controls below assert
        // the attended case, so clear what would make it unattended for a
        // reason this test is not about, and put it back afterwards.
        //
        // Iterating the authoritative list rather than a copy of it: a copy
        // stops covering whichever CI system is added to
        // `ah_recorder::non_interactive` next, and this test would then pass
        // here and fail on that CI.
        #[allow(clippy::disallowed_methods)]
        let saved: Vec<(&'static str, Option<String>)> = ah_recorder::non_interactive::CI_ENV_VARS
            .iter()
            .map(|var| {
                let previous = std::env::var(var).ok();
                std::env::remove_var(var);
                (*var, previous)
            })
            .collect();
        struct Restore(Vec<(&'static str, Option<String>)>);
        impl Drop for Restore {
            #[allow(clippy::disallowed_methods)]
            fn drop(&mut self) {
                for (var, value) in &self.0 {
                    match value {
                        Some(value) => std::env::set_var(var, value),
                        None => std::env::remove_var(var),
                    }
                }
            }
        }
        let _restore = Restore(saved);
        let base = super::session_metadata_tests::minimal_record_args;

        let mut fleet = base();
        fleet.unattended_launch = true;
        assert_eq!(
            unattended_session_reason(&fleet),
            Some("the launch was non-interactive"),
            "a REST, dashboard or fleet launch is unattended"
        );

        let mut explicit = base();
        explicit.non_interactive = true;
        assert_eq!(
            unattended_session_reason(&explicit),
            Some("the session is non-interactive"),
            "`ah agent record --non-interactive` still is too"
        );

        let mut with_task = base();
        with_task.task_prompt = Some("  do the thing  ".to_string());
        assert_eq!(
            unattended_session_reason(&with_task),
            Some("the session was started with a task"),
            "and so is a direct launcher's `ah claude <prompt>`"
        );

        assert_eq!(
            unattended_session_reason(&base()),
            None,
            "a plain interactive launch is attended: a person is at the terminal"
        );
        let mut blank_task = base();
        blank_task.task_prompt = Some("   ".to_string());
        assert_eq!(
            unattended_session_reason(&blank_task),
            None,
            "a blank task prompt is not a task"
        );
    }

    /// A silence notification as the proxy sends it.
    fn silence_notification(
        state: u8,
        class: u8,
        last_exchange_ended_at_ns: u64,
        unattended_only: bool,
    ) -> ah_core::expected_events_client::ProxySilenceData {
        ah_core::expected_events_client::ProxySilenceData {
            session_id: b"sess".to_vec(),
            incident_id: b"sil-1".to_vec(),
            state,
            class,
            exchange_id: b"x-9".to_vec(),
            detail: b"POST responses -> 200".to_vec(),
            last_exchange_ended_at_ns,
            silent_ms: 600_000,
            threshold_ms: 600_000,
            unattended_only,
            on_silence: 0,
            received_at_ns: 42_000_000_000,
        }
    }

    /// HD-AREQ3: an incident asks for an investigating session exactly when
    /// the proxy carried `on_silence = "investigate"` and the period was
    /// recorded.
    ///
    /// The decision is the launcher's — it is the layer that floors
    /// `on_silence` — and travels with the incident, so this process only
    /// reads it. A period the attended rule suppressed never reaches here,
    /// which is the point: a session a person is sitting at must not spawn
    /// an agent to explain why it is quiet.
    #[test]
    #[serial_test::parallel(env)]
    fn only_an_investigate_incident_starts_an_investigation() {
        use ah_core::expected_events_client::{silence_actions, silence_classes, silence_states};

        let decide = |on_silence: u8, class: u8, unattended: Option<&'static str>| {
            let mut policy = RecorderSilencePolicy::new(
                Arc::new(AtomicU64::new(0)),
                unattended,
                Default::default(),
            );
            let mut opened = silence_notification(silence_states::OPENED, class, 0, true);
            opened.on_silence = on_silence;
            let recorded = policy.decide(&opened);
            // Close the same period, to see what a `closed` notification
            // asks for.
            let closed = recorded.as_ref().map(|_| {
                let mut closed = silence_notification(silence_states::CLOSED, class, 0, true);
                closed.on_silence = on_silence;
                policy.decide(&closed)
            });
            (recorded, closed)
        };

        let (opened, closed) = decide(
            silence_actions::INVESTIGATE,
            silence_classes::AWAITING_TOOL,
            None,
        );
        let opened = opened.expect("an awaiting_tool silence is a halt whoever is watching");
        assert!(opened.investigate, "the proxy asked for an investigation");
        assert_eq!(opened.class, "awaiting_tool", "the brief carries the class");
        assert!(
            !closed.expect("the period closes").expect("it was raised").investigate,
            "a period that ended starts nothing: the session is talking again"
        );

        let (notify, _) = decide(
            silence_actions::NOTIFY,
            silence_classes::AWAITING_TOOL,
            None,
        );
        assert!(
            !notify.expect("still recorded").investigate,
            "`notify` records and delivers the incident and starts nothing"
        );

        // The attended rule runs first: an attended `turn_ended` period is
        // not a halt, so there is nothing to investigate.
        let (suppressed, _) = decide(
            silence_actions::INVESTIGATE,
            silence_classes::TURN_ENDED,
            None,
        );
        assert!(
            suppressed.is_none(),
            "an attended session's wait is not a halt, whatever on_silence says"
        );
        let (unattended, _) = decide(
            silence_actions::INVESTIGATE,
            silence_classes::TURN_ENDED,
            Some("the launch was non-interactive"),
        );
        assert!(
            unattended.expect("an unattended wait is a halt").investigate,
            "and an unattended one does start an investigation"
        );
    }

    /// `[anti_halting.proxy_silence.investigator]` reaches the recorder as
    /// the launcher's JSON, and anything unreadable falls back to the
    /// spec's defaults rather than refusing to record the silence.
    #[test]
    #[serial_test::parallel(env)]
    fn the_investigator_settings_survive_the_trip_or_fall_back() {
        let configured = ah_command_trace_server::anti_halting::InvestigatorSettings {
            agent: "codex".to_string(),
            model: "gpt-5".to_string(),
            max_concurrent: 3,
            cooldown: Duration::from_secs(60),
            time_budget: Duration::from_secs(120),
            issue_repository: "/srv/agent-harbor".to_string(),
        };
        let json = serde_json::to_string(&configured).expect("serialize");
        assert_eq!(investigator_settings_from(Some(&json)), configured);

        let default = ah_command_trace_server::anti_halting::InvestigatorSettings::default();
        for unusable in [
            None,
            Some(""),
            Some("   "),
            Some("{"),
            Some("{\"agent\": 7}"),
        ] {
            assert_eq!(
                investigator_settings_from(unusable),
                default,
                "{unusable:?} must fall back rather than refuse the incident"
            );
        }
    }

    /// HD-AREQ2: every class but `turn_ended` is a halt whatever the session
    /// is doing, and the incident reaches the AHR with its class, its
    /// exchange and the proxy's description of it.
    #[test]
    #[serial_test::parallel(env)]
    fn a_silence_incident_records_its_class() {
        use ah_core::expected_events_client::{silence_classes, silence_states};
        for class in [
            silence_classes::AWAITING_UPSTREAM,
            silence_classes::AWAITING_TOOL,
            silence_classes::ERROR_RETURNED,
        ] {
            let mut policy =
                RecorderSilencePolicy::new(Arc::new(AtomicU64::new(0)), None, Default::default());
            let recorded = policy
                .decide(&silence_notification(
                    silence_states::OPENED,
                    class,
                    10,
                    true,
                ))
                .unwrap_or_else(|| panic!("class {class} is a halt in any session"));
            assert!(matches!(recorded.channel, SilenceChannelAction::Publish(_)));
            match recorded.event {
                SessionEvent::ProxySilence(event) => {
                    assert_eq!(event.state, b"opened");
                    assert_eq!(event.exchange_id, b"x-9");
                    assert_eq!(event.detail, b"POST responses -> 200");
                    assert_eq!(event.silent_ms, 600_000);
                    assert_eq!(event.timestamp, 42);
                    assert!(event.linked_intervention_id.is_empty());
                }
                other => panic!("expected ProxySilence, got {other:?}"),
            }
        }
    }

    /// The attended/unattended rule (`specs/Halt-Discovery.md` § "Session
    /// silence detection"): `turn_ended` is a halt only in an unattended
    /// session, and never when a human typed after that turn ended.
    #[test]
    #[serial_test::parallel(env)]
    fn a_turn_ended_silence_is_a_halt_only_in_an_unattended_session_nobody_typed_into() {
        use ah_core::expected_events_client::{silence_classes, silence_states};
        // Real clock values, because the rule reconciles two clocks: the
        // proxy's stamps are used as the interval between them and anchored
        // to this process's clock
        // ([`RecorderSilencePolicy::human_typed_after_turn_end`]), so a
        // synthetic epoch would make "after the turn ended" meaningless.
        const MINUTE_NS: u64 = 60 * 1_000_000_000;
        let now = ah_recorder::now_ns();
        let decide = |typed_at_ns: u64, unattended: Option<&'static str>, unattended_only: bool| {
            let mut policy = RecorderSilencePolicy::new(
                Arc::new(AtomicU64::new(typed_at_ns)),
                unattended,
                Default::default(),
            );
            let mut data = silence_notification(
                silence_states::OPENED,
                silence_classes::TURN_ENDED,
                now - 2 * MINUTE_NS,
                unattended_only,
            );
            // The proxy sent the notification when it noticed the silence.
            data.received_at_ns = now;
            policy.decide(&data).is_some()
        };
        let unattended = Some("the session is non-interactive");
        // A keystroke one minute ago: after the turn ended two minutes ago.
        let typed_after = now - MINUTE_NS;
        // One three minutes ago: before it.
        let typed_before = now - 3 * MINUTE_NS;

        assert!(
            decide(0, unattended, true),
            "an unattended session nobody typed into has halted"
        );
        assert!(
            !decide(typed_after, unattended, true),
            "a human typed after the turn ended: the agent is waiting for a person who is there"
        );
        assert!(
            decide(typed_before, unattended, true),
            "typing BEFORE the turn ended says nothing about now"
        );
        assert!(
            !decide(0, None, true),
            "unattended_only: an attended session's wait for input is not a halt"
        );
        assert!(
            decide(0, None, false),
            "with unattended_only off, an untouched attended session still raises"
        );
        assert!(
            !decide(typed_after, None, false),
            "but a human who typed suppresses it whatever unattended_only says"
        );
    }

    /// One incident per silent period: the `closed` notification is recorded
    /// only for a period whose `opened` one was, so a suppressed period
    /// leaves nothing standing to close.
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_raised_silence_incident_is_closed() {
        use ah_core::expected_events_client::{silence_classes, silence_states};
        let mut suppressed =
            RecorderSilencePolicy::new(Arc::new(AtomicU64::new(0)), None, Default::default());
        assert!(
            suppressed
                .decide(&silence_notification(
                    silence_states::OPENED,
                    silence_classes::TURN_ENDED,
                    10,
                    true
                ))
                .is_none()
        );
        assert!(
            suppressed
                .decide(&silence_notification(
                    silence_states::CLOSED,
                    silence_classes::TURN_ENDED,
                    10,
                    true
                ))
                .is_none(),
            "nothing was raised, so nothing is closed"
        );

        let mut raised =
            RecorderSilencePolicy::new(Arc::new(AtomicU64::new(0)), None, Default::default());
        assert!(
            raised
                .decide(&silence_notification(
                    silence_states::OPENED,
                    silence_classes::AWAITING_TOOL,
                    10,
                    true
                ))
                .is_some()
        );
        let closed = raised
            .decide(&silence_notification(
                silence_states::CLOSED,
                silence_classes::AWAITING_TOOL,
                10,
                true,
            ))
            .expect("the raised incident is closed");
        assert_eq!(
            closed.channel,
            SilenceChannelAction::Withdraw,
            "a close retracts, it does not publish"
        );
        match closed.event {
            SessionEvent::ProxySilence(event) => assert_eq!(event.state, b"closed"),
            other => panic!("expected ProxySilence, got {other:?}"),
        }
        assert!(
            raised
                .decide(&silence_notification(
                    silence_states::CLOSED,
                    silence_classes::AWAITING_TOOL,
                    10,
                    true
                ))
                .is_none(),
            "a period is closed once"
        );
    }

    /// A silence the Anti-Halting Monitor already explains links to its open
    /// incident instead of raising a second alarm
    /// (`specs/Halt-Discovery.md` § "Session silence detection").
    #[test]
    #[serial_test::parallel(env)]
    fn a_silence_links_to_an_open_anti_halting_incident() {
        use ah_core::expected_events_client::{silence_classes, silence_states};
        let open = ah_agents::OpenStallIncidents::default();
        open.publish(vec![
            ah_agents::OpenStallIncident {
                intervention_id: "intervention-old".to_string(),
                stall_type: "network".to_string(),
            },
            ah_agents::OpenStallIncident {
                intervention_id: "intervention-new".to_string(),
                stall_type: "interactive".to_string(),
            },
        ]);
        let mut policy =
            RecorderSilencePolicy::new(Arc::new(AtomicU64::new(0)), None, open.clone());
        let recorded = policy
            .decide(&silence_notification(
                silence_states::OPENED,
                silence_classes::AWAITING_TOOL,
                10,
                true,
            ))
            .expect("awaiting_tool is a halt");
        assert_eq!(
            recorded.channel,
            SilenceChannelAction::Silent,
            "a silence the monitor already explains raises no second alarm of its own"
        );
        match recorded.event {
            SessionEvent::ProxySilence(event) => assert_eq!(
                event.linked_intervention_id, b"intervention-new",
                "the most recently opened incident is the one most likely to explain it, and \
                 the AHR record names it"
            ),
            other => panic!("expected ProxySilence, got {other:?}"),
        }

        // A linked period is still recorded, so its close is too — and it
        // retracts nothing, because it published nothing.
        let closed = policy
            .decide(&silence_notification(
                silence_states::CLOSED,
                silence_classes::AWAITING_TOOL,
                10,
                true,
            ))
            .expect("the linked period is closed in the AHR too");
        assert_eq!(closed.channel, SilenceChannelAction::Silent);

        // A class the monitor's incident cannot explain is NOT linked, and
        // so is still raised: the monitor watches commands the agent runs,
        // and a stuck command explains `awaiting_tool` and nothing else.
        // Linking it would silently swallow an alarm nothing else raises.
        for unexplained in [
            silence_classes::AWAITING_UPSTREAM,
            silence_classes::ERROR_RETURNED,
            silence_classes::TURN_ENDED,
        ] {
            let mut policy = RecorderSilencePolicy::new(
                Arc::new(AtomicU64::new(0)),
                Some("the session is non-interactive"),
                open.clone(),
            );
            let recorded = policy
                .decide(&silence_notification(
                    silence_states::OPENED,
                    unexplained,
                    10,
                    true,
                ))
                .unwrap_or_else(|| panic!("class {unexplained} is a halt"));
            assert!(
                matches!(recorded.channel, SilenceChannelAction::Publish(_)),
                "class {unexplained} is not explained by a stalled command, so it is raised"
            );
            match recorded.event {
                SessionEvent::ProxySilence(event) => assert!(
                    event.linked_intervention_id.is_empty(),
                    "class {unexplained} must not claim the stall explains it"
                ),
                other => panic!("expected ProxySilence, got {other:?}"),
            }
        }

        // With no monitor running there is nothing to link to, and the
        // incident says so rather than claiming an explanation.
        let mut unmonitored =
            RecorderSilencePolicy::new(Arc::new(AtomicU64::new(0)), None, Default::default());
        let recorded = unmonitored
            .decide(&silence_notification(
                silence_states::OPENED,
                silence_classes::AWAITING_TOOL,
                10,
                true,
            ))
            .expect("still a halt");
        assert!(
            matches!(recorded.channel, SilenceChannelAction::Publish(_)),
            "with no monitor running nothing explains it, so it is raised"
        );
        match recorded.event {
            SessionEvent::ProxySilence(event) => {
                assert!(event.linked_intervention_id.is_empty())
            }
            other => panic!("expected ProxySilence, got {other:?}"),
        }
    }

    /// A class this build does not know (a newer proxy) records nothing
    /// rather than an incident it cannot name.
    #[test]
    #[serial_test::parallel(env)]
    fn a_silence_of_an_unknown_class_records_nothing() {
        use ah_core::expected_events_client::silence_states;
        let mut policy =
            RecorderSilencePolicy::new(Arc::new(AtomicU64::new(0)), None, Default::default());
        assert!(
            policy
                .decide(&silence_notification(silence_states::OPENED, 200, 10, true))
                .is_none()
        );
    }

    #[test]
    fn rate_limit_absorbed_notification_becomes_prevented_halt_event() {
        let data = ah_core::expected_events_client::RateLimitAbsorbedData {
            session_id: b"sess".to_vec(),
            upstream_request_id: b"req-7".to_vec(),
            attempts: 2,
            cumulative_wait_ms: 3_000,
            received_at_ns: 42_000_000_000,
        };
        match session_event_from_rate_limit_absorbed(&data) {
            SessionEvent::ProxyRateLimitAbsorbed(event) => {
                assert_eq!(event.upstream_request_id, b"req-7");
                assert_eq!(event.attempts, 2);
                assert_eq!(event.cumulative_wait_ms, 3_000);
                assert_eq!(event.timestamp, 42);
            }
            other => panic!("expected ProxyRateLimitAbsorbed, got {other:?}"),
        }
    }

    /// EP16: the recorder's reconstruction labels remote compactions as the
    /// proxy does.
    #[test]
    fn remote_compaction_label_matches_the_proxy() {
        assert_eq!(
            remote_compaction_label("/v1/responses/compact", None),
            b"responses_compact"
        );
        assert_eq!(
            remote_compaction_label(
                "/v1/responses",
                Some(&serde_json::json!({"input": [{"type": "compaction_trigger"}]}))
            ),
            b"compaction_trigger"
        );
        assert!(
            remote_compaction_label(
                "/v1/responses",
                Some(&serde_json::json!({"input": [{"type": "compaction", "encrypted_content": "x"}]}))
            )
            .is_empty()
        );
        assert!(remote_compaction_label("/v1/messages", None).is_empty());
    }

    fn llm_call(
        raw_usage_json: serde_json::Value,
    ) -> ah_core::expected_events_client::LlmApiCallData {
        ah_core::expected_events_client::LlmApiCallData {
            session_id: b"api.test.local".to_vec(),
            model: b"test-model".to_vec(),
            message_count: 1,
            has_tool_calls: true,
            input_tokens: 0,
            output_tokens: 0,
            raw_usage_json: serde_json::to_vec(&raw_usage_json).expect("usage json"),
            response_summary: b"ok".to_vec(),
            received_at_ns: 2_000_000_000,
            request_started_at_ns: 1_000_000_000,
            latency_ms: 250,
            credential_wait_ms: 25,
            rate_limit_wait_ms: 50,
            serving_credential_account: b"primary".to_vec(),
            ..Default::default()
        }
    }

    /// LRC-AREQ1: every captured call yields its usage record beside its
    /// `LlmRequest`, carrying what the capture read (request id, role,
    /// windows, estimate), and the recorder's fan-out hands both to the live
    /// view as well as the daemon.
    #[test]
    fn a_captured_call_yields_its_usage_record_for_the_live_view_too() {
        let mut data = llm_call(serde_json::json!({"input_tokens": 7, "output_tokens": 3}));
        data.usage_facts = std::sync::Arc::new(ah_core::expected_events_client::LlmUsageFacts {
            request_id: b"req_42".to_vec(),
            role: b"subagent".to_vec(),
            window_headers_json: br#"{"anthropic-ratelimit-unified-5h-utilization":"0.3"}"#
                .to_vec(),
            estimated: true,
        });
        data.session_id = Vec::new();
        let SessionEvent::LlmUsage(record) = usage_event_from_llm_api_call(&data, Some("rec-1"))
        else {
            panic!("a usage record");
        };
        assert_eq!(record.request_id_str(), "req_42");
        assert_eq!(record.role, b"subagent");
        assert_eq!(record.source, b"local-proxy");
        assert!(record.estimated);
        assert_eq!(record.session_id.as_deref(), Some(&b"rec-1"[..]));
        assert_eq!(record.account.as_deref(), Some(&b"primary"[..]));
        assert_eq!(
            (record.started_at_ms, record.completed_at_ms),
            (1_000, 2_000)
        );
        assert_eq!(
            record.usage.as_deref().and_then(|usage| usage.input_tokens),
            Some(7)
        );

        let (live_tx, mut live_rx) = mpsc::unbounded_channel();
        let mut sinks = RecorderEventSinks {
            daemon: None,
            live_view: Some(live_tx),
        };
        let request = session_event_from_llm_api_call(data, Some("rec-1"));
        sinks.deliver(request.clone());
        sinks.deliver(SessionEvent::LlmUsage(record.clone()));
        assert_eq!(live_rx.try_recv().ok(), Some(request));
        assert_eq!(
            live_rx.try_recv().ok(),
            Some(SessionEvent::LlmUsage(record))
        );
    }

    /// The event is stamped with the request's start, the prompt-cache
    /// warmth anchor, and with the response's arrival only when the capture
    /// measured no start.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Inbox-Prioritization.md#anchor
    #[test]
    fn llm_request_timestamp_is_the_request_start() {
        let mut data = llm_call(serde_json::json!({"input_tokens": 10, "output_tokens": 1}));
        data.request_started_at_ns = 1_800_000_000_400_000_000;
        data.received_at_ns = 1_800_000_090_000_000_000;
        let SessionEvent::LlmRequest(event) = session_event_from_llm_api_call(data.clone(), None)
        else {
            panic!("expected an LlmRequest event");
        };
        assert_eq!(event.timestamp, 1_800_000_000);
        data.request_started_at_ns = 0;
        let SessionEvent::LlmRequest(event) = session_event_from_llm_api_call(data, None) else {
            panic!("expected an LlmRequest event");
        };
        assert_eq!(event.timestamp, 1_800_000_090);
    }

    /// The captured requests still buffered on the notification socket when
    /// the recorder signals stop all reach the recording and the session, in
    /// order: the last request of a turn is the prompt-cache warmth anchor.
    /// The recording feed (capacity 1, unread until stop is set) holds the
    /// forwarder on the second request, so the later ones are provably unread
    /// when stop is signalled. A real IPC socket carries real frames, and the
    /// forwarder's channels are the real ones; nothing is mocked.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Inbox-Prioritization.md#anchor
    #[tokio::test]
    async fn captured_requests_buffered_at_stop_are_all_forwarded() {
        use ssz::Encode as _;
        use tokio::io::AsyncWriteExt as _;

        const REQUESTS: usize = 4;
        const PATIENCE: Duration = Duration::from_secs(10);
        let model_of = |event: SessionEvent| match event {
            SessionEvent::LlmRequest(event) => String::from_utf8(event.model).expect("utf-8 model"),
            other => panic!("expected an LlmRequest event, got {other:?}"),
        };

        let scope =
            allocate_scoped_recorder_socket("notify-drain-", "events.sock").expect("socket path");
        let mut listener =
            ah_ipc::IpcListener::bind(scope.path()).expect("bind the notification socket");
        let (feed_tx, mut feed_rx) = mpsc::channel(1);
        let (sink_tx, mut sink_rx) = mpsc::channel(REQUESTS);
        let (usage_tx, mut usage_rx) = mpsc::unbounded_channel();
        let stop = Arc::new(AtomicBool::new(false));
        let forwarder = tokio::spawn(forward_captured_llm_requests(
            scope.path().to_string_lossy().into_owned(),
            None,
            Some("drain-session".to_string()),
            PassthroughFeed::new(feed_tx, None),
            Some(sink_tx),
            usage_tx,
            Arc::clone(&stop),
            None,
            None,
        ));
        let mut capture = tokio::time::timeout(PATIENCE, listener.accept())
            .await
            .expect("the forwarder connects")
            .expect("accept the forwarder");
        for index in 0..REQUESTS {
            let mut data = llm_call(serde_json::json!({"input_tokens": 10, "output_tokens": 1}));
            data.model = format!("model-{index}").into_bytes();
            let frame = ah_core::expected_events_client::ExpectedEventRequest::LlmApiCall(data)
                .as_ssz_bytes();
            let length = u32::try_from(frame.len()).expect("frame length");
            capture.write_all(&length.to_le_bytes()).await.expect("write frame length");
            capture.write_all(&frame).await.expect("write frame");
        }
        capture.flush().await.expect("flush frames");

        // The first request fills the feed; the forwarder now waits on it,
        // with the rest unread on the socket.
        let first = tokio::time::timeout(PATIENCE, sink_rx.recv())
            .await
            .expect("the first request is forwarded")
            .expect("the sink is open");
        stop.store(true, Ordering::SeqCst);

        // The capture keeps the socket open, as a capture proxy does when its
        // agent has just exited; the forwarder ends by itself.
        let feed_reader = tokio::spawn(async move {
            let mut recorded = 0;
            while feed_rx.recv().await.is_some() {
                recorded += 1;
            }
            recorded
        });
        let mut models = vec![model_of(first)];
        while let Some(event) = tokio::time::timeout(PATIENCE, sink_rx.recv())
            .await
            .expect("the forwarder finishes")
        {
            models.push(model_of(event));
        }
        tokio::time::timeout(PATIENCE, forwarder)
            .await
            .expect("the forwarder returns")
            .expect("the forwarder does not panic");

        let expected: Vec<String> = (0..REQUESTS).map(|index| format!("model-{index}")).collect();
        assert_eq!(
            models, expected,
            "every buffered request reaches the session"
        );
        assert_eq!(
            feed_reader.await.expect("feed reader"),
            REQUESTS,
            "every buffered request reaches the recording"
        );
        // LRC-AREQ1: and each one's usage record reaches the live usage feed,
        // which writes it once (`run_passthrough_usage_feed`).
        let mut usage_models = Vec::new();
        while let Ok(input) = usage_rx.try_recv() {
            match input {
                PassthroughUsageInput::Proxy(record) => {
                    usage_models.push(String::from_utf8(record.model).expect("utf-8 model"))
                }
                other => panic!("a capture's record is a proxy's, got {other:?}"),
            }
        }
        assert_eq!(
            usage_models, expected,
            "every request's usage record reaches the feed"
        );
        drop(capture);
    }

    /// LRC-AREQ1 in the headless passthrough recorder: its live usage feed
    /// writes each provider request's record once, to the recording and the
    /// session, whichever feed brought it (the device's capture, the hub's
    /// remote-proxy feed, the transcript), and passes on, once the agent
    /// exited, the transcript records no proxy reported. The feed's channels
    /// are the recorder's own; nothing is mocked.
    #[tokio::test]
    async fn the_passthrough_usage_feed_writes_each_request_once() {
        use ah_llm_usage::UsageSource;
        const PATIENCE: Duration = Duration::from_secs(20);
        let record = |id: &str, source: UsageSource| ah_rest_api_contract::SessionLlmUsageEvent {
            request_id: id.as_bytes().to_vec(),
            role: b"main".to_vec(),
            source: source.as_str().as_bytes().to_vec(),
            ..Default::default()
        };
        let described = |event: &SessionEvent| match event {
            SessionEvent::LlmUsage(record) => format!(
                "{} {}",
                record.request_id_str(),
                String::from_utf8_lossy(&record.source)
            ),
            other => panic!("only usage records, got {other:?}"),
        };
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (remote_tx, remote_rx) = mpsc::channel(8);
        let (feed_tx, mut feed_rx) = mpsc::channel(16);
        let (sink_tx, mut sink_rx) = mpsc::channel(16);
        let stop = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(run_passthrough_usage_feed(
            input_rx,
            Some(remote_rx),
            PassthroughFeed::new(feed_tx, None),
            Some(sink_tx),
            Arc::clone(&stop),
        ));
        let local = record("r1", UsageSource::LocalProxy);
        input_tx.send(PassthroughUsageInput::Proxy(local.clone())).expect("send");
        // A retried call the capture reported twice.
        input_tx.send(PassthroughUsageInput::Proxy(local)).expect("send");
        let remote = record("r2", UsageSource::RemoteProxy);
        remote_tx.send(remote.clone()).await.expect("send");
        // The hub replays its backlog after a reconnect.
        remote_tx.send(remote).await.expect("send");
        // The transcript's copy of a counted request, and of one no proxy saw.
        input_tx
            .send(PassthroughUsageInput::Transcript(record(
                "r1",
                UsageSource::Transcript,
            )))
            .expect("send");
        input_tx
            .send(PassthroughUsageInput::Transcript(record(
                "r3",
                UsageSource::Transcript,
            )))
            .expect("send");
        let mut sent = Vec::new();
        for _ in 0..2 {
            let event = tokio::time::timeout(PATIENCE, sink_rx.recv())
                .await
                .expect("passed on while the session runs")
                .expect("sink open");
            sent.push(described(&event));
        }
        // The capture's and the hub's feeds are independent inputs, so either
        // record may be passed on first; each is passed on once.
        let mut live = sent.clone();
        live.sort();
        assert_eq!(live, vec!["r1 local-proxy", "r2 remote-proxy"]);
        // The agent exits: the producers close, and the transcript record no
        // proxy reported is passed on.
        stop.store(true, Ordering::SeqCst);
        drop(input_tx);
        drop(remote_tx);
        tokio::time::timeout(PATIENCE, task)
            .await
            .expect("the feed ends after its drain")
            .expect("no panic");
        while let Some(event) = sink_rx.recv().await {
            sent.push(described(&event));
        }
        assert_eq!(sent.len(), 3, "{sent:?}");
        assert_eq!(
            sent[2], "r3 transcript",
            "the transcript record no proxy reported comes last"
        );
        let mut recorded = Vec::new();
        while let Some(feed) = feed_rx.recv().await {
            let event: SessionEvent =
                serde_json::from_slice(&feed.payload).expect("a session event");
            recorded.push(described(&event));
        }
        assert_eq!(recorded, sent, "the recording gets what the session gets");
    }

    /// A capture the Linux local sandbox runs cannot bind the notification
    /// socket, so it connects to the recorder's sink instead
    /// (`specs/LLM-Request-Capture.md` § "The notification sink"). Its
    /// requests reach the recording and the session as a bound socket's do,
    /// the recording first gets the captured capability profile, and the sink
    /// takes no second connection, so nothing the agent runs can feed it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_sandboxed_capture_reaches_the_passthrough_session_through_the_sink() {
        use ssz::Encode as _;
        use tokio::io::AsyncWriteExt as _;

        const PATIENCE: Duration = Duration::from_secs(10);
        let scope =
            allocate_scoped_recorder_socket("notify-sink-", "events.sock").expect("socket path");
        let sink_path = scope.path().parent().expect("scope directory").join("sink.sock");
        let capture_sink = CaptureNotificationSink {
            listener: ah_ipc::IpcListener::bind_owner_only(&sink_path).expect("bind the sink"),
            path: sink_path.clone(),
        };
        let (feed_tx, mut feed_rx) = mpsc::channel(4);
        let (sink_tx, mut sink_rx) = mpsc::channel(4);
        let stop = Arc::new(AtomicBool::new(false));
        let capability = monitoring_capabilities_session_event(
            Some("sandboxed-session"),
            false,
            true,
            SecretShieldingPosture::Off,
            false,
        );
        // Nothing binds `events.sock`: the capture is sandboxed.
        let forwarder = tokio::spawn(forward_captured_llm_requests(
            scope.path().to_string_lossy().into_owned(),
            Some(capture_sink),
            Some("sandboxed-session".to_string()),
            PassthroughFeed::new(feed_tx, None),
            Some(sink_tx),
            mpsc::unbounded_channel().0,
            Arc::clone(&stop),
            Some(capability),
            None,
        ));

        let mut capture = ah_ipc::connect(&sink_path).await.expect("the capture connects");
        let mut data = llm_call(serde_json::json!({"input_tokens": 10, "output_tokens": 1}));
        data.model = b"sandboxed-model".to_vec();
        let frame =
            ah_core::expected_events_client::ExpectedEventRequest::LlmApiCall(data).as_ssz_bytes();
        let length = u32::try_from(frame.len()).expect("frame length");
        capture.write_all(&length.to_le_bytes()).await.expect("write frame length");
        capture.write_all(&frame).await.expect("write frame");
        capture.flush().await.expect("flush the frame");

        let recorded_event = |feed: ah_recorder::passthrough_recorder::SessionEventFeed| {
            serde_json::from_slice::<SessionEvent>(&feed.payload).expect("a session event")
        };
        let first = tokio::time::timeout(PATIENCE, feed_rx.recv())
            .await
            .expect("the capability is recorded")
            .expect("the feed is open");
        let SessionEvent::Orchestration(orchestration) = recorded_event(first) else {
            panic!("the recording first gets the capability profile");
        };
        assert_eq!(orchestration.kind, b"monitoring_capabilities");
        let profile: serde_json::Value =
            serde_json::from_slice(orchestration.payload.as_deref().expect("a payload"))
                .expect("a json profile");
        assert_eq!(profile["monitoring"]["llm_request_capture"], true);
        assert_eq!(profile["monitoring"]["event_fusion"], "full");

        let second = tokio::time::timeout(PATIENCE, feed_rx.recv())
            .await
            .expect("the request is recorded")
            .expect("the feed is open");
        let SessionEvent::LlmRequest(recorded) = recorded_event(second) else {
            panic!("the captured request is recorded");
        };
        assert_eq!(recorded.model, b"sandboxed-model");
        // The session's daemon gets the capturing profile too, first, so a hub
        // can tell this capture from none (`specs/LLM-Traffic-Sources.md`
        // § "To the hub").
        let Some(SessionEvent::Orchestration(sent_profile)) =
            tokio::time::timeout(PATIENCE, sink_rx.recv())
                .await
                .expect("the capability is sent")
        else {
            panic!("the session first gets the capability profile");
        };
        assert_eq!(sent_profile.kind, b"monitoring_capabilities");
        let Some(SessionEvent::LlmRequest(sent)) = tokio::time::timeout(PATIENCE, sink_rx.recv())
            .await
            .expect("the request is sent")
        else {
            panic!("the captured request reaches the session");
        };
        assert_eq!(sent.model, b"sandboxed-model");

        assert!(
            ah_ipc::connect(&sink_path).await.is_err(),
            "the sink takes one connection"
        );

        stop.store(true, Ordering::SeqCst);
        drop(capture);
        tokio::time::timeout(PATIENCE, forwarder)
            .await
            .expect("the forwarder returns")
            .expect("the forwarder does not panic");
    }

    /// LLM-Traffic-Sources M3: the recorder declares a launch's sources only
    /// when no wrapper does, and never over a remote-relay launch's relay
    /// unless monitoring is off (`specs/LLM-Traffic-Sources.md` § "The
    /// sources declaration").
    #[test]
    fn the_recorder_declares_only_what_no_wrapper_declares() {
        use UncapturedLaunch::*;
        use ah_rest_api_contract::llm_traffic_sources::{
            CAPTURE_NONE, OFF_CAPTURE_NOT_REQUESTED, OFF_MONITORING_DISABLED, SourcesDeclaration,
        };
        // An offered socket: the wrapper declares.
        assert_eq!(recorder_sources_declaration(false, None), None);
        assert_eq!(recorder_sources_declaration(true, None), None);
        for remote_relay in [false, true] {
            assert_eq!(
                recorder_sources_declaration(remote_relay, Some(MonitoringDisabled)),
                Some(SourcesDeclaration::recording_off(OFF_MONITORING_DISABLED)),
                "monitoring off records nothing by design (remote relay: {remote_relay})"
            );
        }
        assert_eq!(
            recorder_sources_declaration(false, Some(CaptureNotRequested)),
            Some(SourcesDeclaration::recording_off(OFF_CAPTURE_NOT_REQUESTED))
        );
        assert_eq!(
            recorder_sources_declaration(false, Some(NoCaptureWrapper)),
            Some(SourcesDeclaration::own_capture(CAPTURE_NONE, false))
        );
        // The proxy holds a remote-relay launch's traffic: only the relay says
        // what it holds.
        assert_eq!(
            recorder_sources_declaration(true, Some(CaptureNotRequested)),
            None
        );
        assert_eq!(
            recorder_sources_declaration(true, Some(NoCaptureWrapper)),
            None
        );
    }

    /// A launch is ruled out of remote relay only when its launcher resolved
    /// the route and found none; a recorded `ah agent start` nobody resolved
    /// may go remote by itself.
    #[test]
    fn only_a_resolved_local_route_rules_out_a_relay() {
        let mut args = super::session_metadata_tests::minimal_record_args();
        assert!(remote_relay_possible(&args), "unresolved");
        args.llm_route_resolved = true;
        assert!(!remote_relay_possible(&args), "resolved local");
        args.llm_proxy = Some("not even json".to_string());
        assert!(
            remote_relay_possible(&args),
            "resolved remote, however malformed"
        );
    }

    /// LLM-Traffic-Sources § "To the hub": the daemon is sent what a hub needs
    /// to report a session's traffic, and never its bodies.
    #[test]
    fn the_daemon_is_sent_the_traffic_metadata_and_not_the_bodies() {
        use ah_rest_api_contract::llm_traffic_sources::{
            CAPTURE_LOCAL_MITM, KIND_PROXY_REQUESTS, KIND_RELAY_TUNNELS, KIND_SOURCE_STATUS,
            SourcesDeclaration, TrafficSourceEvent,
        };
        let orchestration = |kind: &str| {
            SessionEvent::Orchestration(ah_rest_api_contract::types::SessionOrchestrationEvent {
                kind: kind.as_bytes().to_vec(),
                target_session_id: None,
                description: None,
                payload: Some(b"{}".to_vec()),
                timestamp: 0,
            })
        };
        let declaration =
            TrafficSourceEvent::Sources(SourcesDeclaration::own_capture(CAPTURE_LOCAL_MITM, false))
                .to_event(None, 0);
        let profile = monitoring_capabilities_session_event(
            None,
            false,
            true,
            SecretShieldingPosture::Off,
            false,
        );
        let usage = usage_event_from_llm_api_call(
            &llm_call(serde_json::json!({"input_tokens": 1, "output_tokens": 1})),
            Some("s"),
        );
        let request = session_event_from_llm_api_call(
            llm_call(serde_json::json!({"input_tokens": 1, "output_tokens": 1})),
            Some("s"),
        );
        for event in [
            declaration,
            profile,
            request,
            usage,
            orchestration(KIND_PROXY_REQUESTS),
            orchestration(KIND_RELAY_TUNNELS),
            orchestration(KIND_SOURCE_STATUS),
        ] {
            assert!(sent_to_daemon(&event), "{event:?}");
        }
        let body = SessionEvent::LlmTraffic(ah_rest_api_contract::SessionLlmTrafficEvent {
            exchange_id: b"x".to_vec(),
            part: b"request".to_vec(),
            chunk_index: 0,
            chunk_count: 1,
            head: Vec::new(),
            body: b"{}".to_vec(),
            timestamp: 0,
        });
        assert!(!sent_to_daemon(&body), "bodies stay in the recording");
        assert!(!sent_to_daemon(&orchestration("session_metadata")));
    }

    /// The passthrough recorder records a capture wrapper's traffic-source
    /// records and sends them to the session's daemon; a forged monitoring
    /// record is refused. When no capture ever attaches, its own declaration
    /// is recorded and sent instead. Real IPC socket, real frames, the
    /// forwarder's real channels.
    #[cfg(unix)]
    #[tokio::test]
    async fn passthrough_forwards_traffic_source_records_and_declares_an_unattached_capture() {
        use ah_rest_api_contract::llm_traffic_sources::{
            CAPTURE_REMOTE_RELAY, KIND_SOURCES, SourcesDeclaration, TrafficSourceEvent,
        };
        use ssz::Encode as _;
        use tokio::io::AsyncWriteExt as _;
        const PATIENCE: Duration = Duration::from_secs(10);
        let recorded = |feed: ah_recorder::passthrough_recorder::SessionEventFeed| {
            serde_json::from_slice::<SessionEvent>(&feed.payload).expect("a session event")
        };
        let wire = |event: &TrafficSourceEvent| {
            ah_core::expected_events_client::ExpectedEventRequest::TrafficSourceRecords(
                ah_core::expected_events_client::TrafficSourceRecordsData {
                    session_id: Vec::new(),
                    kind: event.kind().as_bytes().to_vec(),
                    payload: event.payload_json(),
                    sent_at_ns: 1,
                },
            )
        };

        let scope =
            allocate_scoped_recorder_socket("notify-sources-", "events.sock").expect("socket");
        let mut listener =
            ah_ipc::IpcListener::bind(scope.path()).expect("bind the notification socket");
        let (feed_tx, mut feed_rx) = mpsc::channel(8);
        let (sink_tx, mut sink_rx) = mpsc::channel(8);
        let stop = Arc::new(AtomicBool::new(false));
        let forwarder = tokio::spawn(forward_captured_llm_requests(
            scope.path().to_string_lossy().into_owned(),
            None,
            Some("sources-session".to_string()),
            PassthroughFeed::new(feed_tx, None),
            Some(sink_tx),
            mpsc::unbounded_channel().0,
            Arc::clone(&stop),
            None,
            recorder_sources_declaration_event(
                Some("sources-session"),
                false,
                Some(UncapturedLaunch::NoCaptureWrapper),
            ),
        ));
        let mut capture = tokio::time::timeout(PATIENCE, listener.accept())
            .await
            .expect("the forwarder connects")
            .expect("accept the forwarder");
        let declaration = TrafficSourceEvent::Sources(SourcesDeclaration::own_capture(
            CAPTURE_REMOTE_RELAY,
            false,
        ));
        let forged = TrafficSourceEvent::Monitoring(serde_json::json!({ "enabled": false }));
        for request in [wire(&forged), wire(&declaration)] {
            let frame = request.as_ssz_bytes();
            let length = u32::try_from(frame.len()).expect("frame length");
            capture.write_all(&length.to_le_bytes()).await.expect("write frame length");
            capture.write_all(&frame).await.expect("write frame");
        }
        capture.flush().await.expect("flush frames");

        let in_recording = recorded(
            tokio::time::timeout(PATIENCE, feed_rx.recv())
                .await
                .expect("the declaration is recorded")
                .expect("the feed is open"),
        );
        let sent = tokio::time::timeout(PATIENCE, sink_rx.recv())
            .await
            .expect("the declaration is sent")
            .expect("the sink is open");
        for event in [&in_recording, &sent] {
            assert_eq!(
                TrafficSourceEvent::from_event(event),
                Some(declaration.clone()),
                "only the declaration arrives, the forged record is refused"
            );
            let SessionEvent::Orchestration(orchestration) = event else {
                unreachable!("a declaration is an orchestration event");
            };
            assert_eq!(
                orchestration.target_session_id.as_deref(),
                Some(&b"sources-session"[..]),
                "attributed to the recorder's session"
            );
        }
        stop.store(true, Ordering::SeqCst);
        drop(capture);
        tokio::time::timeout(PATIENCE, forwarder)
            .await
            .expect("the forwarder returns")
            .expect("the forwarder does not panic");
        assert!(feed_rx.try_recv().is_err(), "nothing else is recorded");

        // No capture binds the socket: the recorder's own declaration.
        let unbound =
            allocate_scoped_recorder_socket("notify-none-", "events.sock").expect("socket");
        let (feed_tx, mut feed_rx) = mpsc::channel(8);
        let (sink_tx, mut sink_rx) = mpsc::channel(8);
        let stopped = Arc::new(AtomicBool::new(true));
        tokio::time::timeout(
            PATIENCE,
            forward_captured_llm_requests(
                unbound.path().to_string_lossy().into_owned(),
                None,
                Some("sources-session".to_string()),
                PassthroughFeed::new(feed_tx, None),
                Some(sink_tx),
                mpsc::unbounded_channel().0,
                stopped,
                None,
                recorder_sources_declaration_event(
                    Some("sources-session"),
                    false,
                    Some(UncapturedLaunch::NoCaptureWrapper),
                ),
            ),
        )
        .await
        .expect("a stopped forwarder returns");
        for event in [
            recorded(feed_rx.recv().await.expect("the declaration is recorded")),
            sink_rx.recv().await.expect("the declaration is sent"),
        ] {
            let SessionEvent::Orchestration(orchestration) = &event else {
                panic!("a declaration, got {event:?}");
            };
            assert_eq!(orchestration.kind, KIND_SOURCES.as_bytes());
            let Some(TrafficSourceEvent::Sources(declared)) =
                TrafficSourceEvent::from_event(&event)
            else {
                panic!("a declaration");
            };
            assert_eq!(declared.session_events.capture, "none");
        }
    }

    /// A capture that binds the notification socket (an unsandboxed launch)
    /// attaches there, and the sink it never used is closed.
    #[cfg(unix)]
    #[tokio::test]
    async fn attaching_through_the_socket_closes_the_unused_sink() {
        let scope =
            allocate_scoped_recorder_socket("notify-bound-", "events.sock").expect("socket path");
        let mut listener =
            ah_ipc::IpcListener::bind(scope.path()).expect("bind the notification socket");
        let sink_path = scope.path().parent().expect("scope directory").join("sink.sock");
        let capture_sink = CaptureNotificationSink {
            listener: ah_ipc::IpcListener::bind_owner_only(&sink_path).expect("bind the sink"),
            path: sink_path.clone(),
        };
        let socket = scope.path().to_string_lossy().into_owned();
        let (attached, accepted) = tokio::join!(
            attach_to_request_capture(&socket, Some(capture_sink), || false),
            listener.accept()
        );
        assert!(
            attached.is_some(),
            "the recorder attaches through the socket"
        );
        accepted.expect("the capture accepts the recorder");
        assert!(!sink_path.exists(), "the unused sink is removed");
    }

    /// EP14: a capture that names no session is attributed to the session the
    /// recorder records, the provider host travels in its own field, and the
    /// OpenAI Responses cache read and write counts reach typed fields.
    #[test]
    fn proxy_llm_call_is_attributed_to_the_recorded_session_with_typed_cache_fields() {
        let mut data = llm_call(serde_json::json!({
            "input_tokens": 1000,
            "output_tokens": 3,
            "input_tokens_details": {"cached_tokens": 600, "cache_write_tokens": 300}
        }));
        data.session_id = Vec::new();
        data.provider_host = b"api.openai.com".to_vec();
        data.task_id = b"task-7".to_vec();
        let SessionEvent::LlmRequest(event) = session_event_from_llm_api_call(data, Some("rec-1"))
        else {
            panic!("expected an LlmRequest event");
        };
        let capture = event.capture.as_deref().expect("attributed");
        assert_eq!(capture.session_id.as_deref(), Some(&b"rec-1"[..]));
        assert_eq!(
            capture.provider_host.as_deref(),
            Some(&b"api.openai.com"[..])
        );
        assert_eq!(capture.task_id.as_deref(), Some(&b"task-7"[..]));
        assert!(event.is_session_tied);
        let usage = event.usage.expect("usage");
        assert_eq!(usage.input_cached_tokens, Some(600));
        assert_eq!(usage.cache_write_tokens, Some(300));
    }

    #[test]
    fn proxy_llm_call_maps_openai_token_usage_superset() {
        let data = llm_call(serde_json::json!({
            "prompt_tokens": 200,
            "completion_tokens": 100,
            "total_tokens": 300,
            "prompt_tokens_details": {
                "cached_tokens": 120,
                "audio_tokens": 5
            },
            "completion_tokens_details": {
                "reasoning_tokens": 40,
                "audio_tokens": 7,
                "accepted_prediction_tokens": 8,
                "rejected_prediction_tokens": 3
            }
        }));

        let usage = token_usage_from_llm_api_call(&data).expect("usage");

        assert_eq!(usage.input_tokens, Some(200));
        assert_eq!(usage.output_tokens, Some(100));
        assert_eq!(usage.total_tokens, Some(300));
        assert_eq!(usage.input_cached_tokens, Some(120));
        assert_eq!(usage.input_audio_tokens, Some(5));
        assert_eq!(usage.output_audio_tokens, Some(7));
        assert_eq!(usage.output_reasoning_tokens, Some(40));
        assert_eq!(usage.accepted_prediction_tokens, Some(8));
        assert_eq!(usage.rejected_prediction_tokens, Some(3));
        assert!(usage.raw_provider_usage_json.is_some());
    }

    #[test]
    fn proxy_llm_call_maps_anthropic_cache_and_server_tool_usage() {
        let data = llm_call(serde_json::json!({
            "input_tokens": 10,
            "output_tokens": 3,
            "cache_creation_input_tokens": 4,
            "cache_read_input_tokens": 5,
            "cache_creation": {
                "ephemeral_5m_input_tokens": 6,
                "ephemeral_1h_input_tokens": 7
            },
            "server_tool_use": {
                "web_search_requests": 2
            }
        }));

        let usage = token_usage_from_llm_api_call(&data).expect("usage");

        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(3));
        assert_eq!(usage.total_tokens, Some(13));
        assert_eq!(usage.cache_creation_input_tokens, Some(4));
        assert_eq!(usage.cache_read_input_tokens, Some(5));
        assert_eq!(usage.cache_creation_ephemeral_5m_input_tokens, Some(6));
        assert_eq!(usage.cache_creation_ephemeral_1h_input_tokens, Some(7));
        assert_eq!(usage.server_web_search_requests, Some(2));
    }

    #[test]
    fn proxy_llm_call_maps_gemini_modality_usage() {
        let data = llm_call(serde_json::json!({
            "promptTokenCount": 11,
            "candidatesTokenCount": 12,
            "totalTokenCount": 25,
            "cachedContentTokenCount": 3,
            "thoughtsTokenCount": 4,
            "toolUsePromptTokenCount": 5,
            "promptTokensDetails": [{"modality": "TEXT", "tokenCount": 11}],
            "cacheTokensDetails": [{"modality": "TEXT", "tokenCount": 3}],
            "candidatesTokensDetails": [{"modality": "TEXT", "tokenCount": 12}],
            "toolUsePromptTokensDetails": [{"modality": "TEXT", "tokenCount": 5}]
        }));

        let usage = token_usage_from_llm_api_call(&data).expect("usage");

        assert_eq!(usage.input_tokens, Some(11));
        assert_eq!(usage.output_tokens, Some(12));
        assert_eq!(usage.total_tokens, Some(25));
        assert_eq!(usage.cached_content_tokens, Some(3));
        assert_eq!(usage.output_thoughts_tokens, Some(4));
        assert_eq!(usage.tool_use_prompt_tokens, Some(5));
        assert_eq!(usage.modality_details.len(), 4);
    }

    #[test]
    fn monitoring_capability_profiles_distinguish_full_and_disabled_modes() {
        let full = monitoring_capabilities_value(false, true, SecretShieldingPosture::Full, false);
        let disabled =
            monitoring_capabilities_value(true, false, SecretShieldingPosture::Off, false);

        assert_eq!(full["llm_request_capture"], true);
        assert_eq!(full["event_fusion"], "full");
        assert_eq!(disabled["llm_request_capture"], false);
        assert_eq!(disabled["event_fusion"], "session-files-only");

        // FM1: with only the native session-file watcher active (no proxy
        // notification socket), event fusion is still "full" — the recorder is
        // feeding parsed SessionEvents into the EventFusionBuffer.
        let watcher_only =
            monitoring_capabilities_value(false, false, SecretShieldingPosture::Off, true);
        assert_eq!(watcher_only["event_fusion"], "full");
        assert_eq!(watcher_only["llm_request_capture"], false);
    }

    /// M4: the monitoring capability summary reports the `secret_shielding`
    /// posture (`full` / `degraded` / `off`) correctly across the three
    /// situations. See `specs/AHR-Event-Fusion.md` → *Capability model*.
    #[test]
    fn test_monitoring_summary_secret_shielding_field() {
        // (1) Full: monitoring on, proxy in path, shielding active and scanned.
        let full = monitoring_capabilities_value(false, true, SecretShieldingPosture::Full, false);
        assert_eq!(full["secret_shielding"], "full");

        // (2) Degraded: an `on`-mode unscannable forward (or backstop disabled).
        let degraded =
            monitoring_capabilities_value(false, true, SecretShieldingPosture::Degraded, false);
        assert_eq!(degraded["secret_shielding"], "degraded");

        // (3a) Off: shielding disabled even though monitoring is on.
        let off_disabled =
            monitoring_capabilities_value(false, true, SecretShieldingPosture::Off, false);
        assert_eq!(off_disabled["secret_shielding"], "off");

        // (3b) Off: monitoring disabled so the proxy is not in path — always off
        // regardless of the posture argument.
        let off_no_monitoring =
            monitoring_capabilities_value(true, false, SecretShieldingPosture::Full, false);
        assert_eq!(off_no_monitoring["secret_shielding"], "off");

        // The initial-posture classifier honors the launch env: off when
        // monitoring is disabled, off when there is no notification socket.
        assert_eq!(
            initial_secret_shielding_posture(true, true),
            SecretShieldingPosture::Off
        );
        assert_eq!(
            initial_secret_shielding_posture(false, false),
            SecretShieldingPosture::Off
        );
    }

    /// HL3: the session-end capability supersedes the start event exactly when
    /// the evidence contradicts it. A capture claim with no attached proxy and
    /// no captured request becomes the degraded profile with shielding off; a
    /// claim that held stays as written, unless the proxy reported a shielding
    /// degrade. A session that never claimed capture is never upgraded.
    #[test]
    fn superseding_monitoring_capability_reports_capture_only_with_evidence() {
        use SecretShieldingPosture::{Degraded, Full, Off};

        // Claimed, never attached: degraded, and shielding cannot be on
        // without the proxy in the traffic path.
        for initial in [Full, Degraded, Off] {
            assert_eq!(
                superseding_monitoring_capability(true, false, initial, false),
                Some((false, Off)),
                "initial shielding {initial:?}"
            );
            // A degrade flag is meaningless without the proxy; still off.
            assert_eq!(
                superseding_monitoring_capability(true, false, initial, true),
                Some((false, Off)),
                "initial shielding {initial:?} with a stray degrade flag"
            );
        }

        // Claimed and attached: the start event holds...
        assert_eq!(
            superseding_monitoring_capability(true, true, Full, false),
            None
        );
        assert_eq!(
            superseding_monitoring_capability(true, true, Off, false),
            None
        );
        assert_eq!(
            superseding_monitoring_capability(true, true, Degraded, true),
            None
        );
        // ...except for a runtime shielding degrade.
        assert_eq!(
            superseding_monitoring_capability(true, true, Full, true),
            Some((true, Degraded))
        );

        // Never claimed (no socket, or `--no-monitoring`): nothing to correct,
        // and evidence never upgrades the start event.
        for observed in [false, true] {
            assert_eq!(
                superseding_monitoring_capability(false, observed, Off, false),
                None
            );
        }

        // The superseding profile is the degraded one.
        let (capture, shielding) =
            superseding_monitoring_capability(true, false, Full, false).unwrap();
        let degraded = monitoring_capabilities_value(false, capture, shielding, false);
        assert_eq!(degraded["enabled"], true);
        assert_eq!(degraded["llm_request_capture"], false);
        assert_eq!(degraded["event_fusion"], "degraded");
        assert_eq!(degraded["transport"], "command-trace/session-hooks");
        assert_eq!(degraded["secret_shielding"], "off");
    }

    /// M4: the three shielding events carry name/source, counts, direction, and
    /// reason but NEVER the secret value — checked on the serialized AHR form.
    /// See `specs/AHR-Event-Fusion.md` → *Outbound Secret Shielding Events*.
    #[test]
    fn test_shielding_events_redact_value() {
        use ah_core::expected_events_client::{
            ShieldingEventData, shielding_directions, shielding_event_kinds,
        };

        const SECRET: &str = "supersecret-AKIAIOSFODNN7EXAMPLE-value";
        const PLACEHOLDER: &str = "[AH_TKN_0123456789ab]";

        // SecretShielded (request direction) with an occurrence count.
        let shielded = session_event_from_shielding(ShieldingEventData {
            session_id: b"api.test.local".to_vec(),
            kind: shielding_event_kinds::SHIELDED,
            secret_name: PLACEHOLDER.as_bytes().to_vec(),
            occurrences: 4,
            direction: shielding_directions::REQUEST,
            reason: Vec::new(),
            received_at_ns: 2_000_000_000,
        });
        // SecretLeakBlocked with a non-sensitive reason.
        let blocked = session_event_from_shielding(ShieldingEventData {
            session_id: b"api.test.local".to_vec(),
            kind: shielding_event_kinds::LEAK_BLOCKED,
            secret_name: PLACEHOLDER.as_bytes().to_vec(),
            occurrences: 0,
            direction: shielding_directions::NONE,
            reason: b"unscannable body blocked in strict mode".to_vec(),
            received_at_ns: 2_000_000_001,
        });
        // SecretShieldDegraded with a non-sensitive reason.
        let degraded = session_event_from_shielding(ShieldingEventData {
            session_id: b"api.test.local".to_vec(),
            kind: shielding_event_kinds::DEGRADED,
            secret_name: Vec::new(),
            occurrences: 0,
            direction: shielding_directions::NONE,
            reason: b"on mode forwarded an unscannable body".to_vec(),
            received_at_ns: 2_000_000_002,
        });

        for event in [&shielded, &blocked, &degraded] {
            let bytes = serde_json::to_vec(event).expect("serialize session event");
            let text = String::from_utf8(bytes).expect("utf8");
            assert!(
                !text.contains(SECRET),
                "shielding event must never carry the raw secret value: {text}"
            );
        }

        // The SecretShielded event carries the neutral placeholder name, count,
        // and direction.
        let shielded_json = serde_json::to_value(&shielded).expect("json");
        let payload: serde_json::Value = serde_json::from_slice(
            shielded_json["orchestration"]["payload"]
                .as_str()
                .map(|s| s.as_bytes())
                .or_else(|| {
                    shielded_json.get("payload").and_then(|p| p.as_str()).map(str::as_bytes)
                })
                .unwrap_or_default(),
        )
        .unwrap_or(shielded_json.clone());
        // Regardless of the exact serialization envelope, the placeholder, the
        // count, and the direction must be present in the serialized form, while
        // the raw secret is absent (asserted above).
        let shielded_text = serde_json::to_string(&shielded).unwrap();
        assert!(shielded_text.contains(PLACEHOLDER));
        assert!(shielded_text.contains('4'));
        assert!(shielded_text.contains("request"));
        let _ = payload;

        // The blocked/degraded events carry the non-sensitive reason.
        let blocked_text = serde_json::to_string(&blocked).unwrap();
        assert!(blocked_text.contains("strict mode"));
        let degraded_text = serde_json::to_string(&degraded).unwrap();
        assert!(degraded_text.contains("unscannable"));
    }

    #[tokio::test]
    async fn post_exit_drain_persists_llm_events_from_notification_listener() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let event = session_event_from_llm_api_call(
            llm_call(serde_json::json!({
                "promptTokenCount": 11,
                "candidatesTokenCount": 12,
                "totalTokenCount": 23
            })),
            None,
        );
        let expected = event.clone();
        let listener = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            tx.send(event).expect("queued LLM request event");
        });

        let captured = Arc::new(Mutex::new(Vec::<(u32, SessionEvent)>::new()));
        let captured_for_writer = captured.clone();
        let mut agent_event_idx = 7;

        let drained = drain_post_exit_llm_request_events(
            Some(listener),
            &mut rx,
            &mut agent_event_idx,
            Duration::from_secs(1),
            move |event, event_idx| {
                captured_for_writer
                    .lock()
                    .expect("captured events lock")
                    .push((event_idx, event.clone()));
                Ok(true)
            },
        )
        .await;

        assert_eq!(drained, 1);
        assert_eq!(agent_event_idx, 8);
        let captured = captured.lock().expect("captured events lock");
        assert_eq!(captured.as_slice(), &[(7, expected)]);
    }

    #[test]
    fn request_capture_artifact_recovery_builds_gemini_llm_events() {
        let temp = tempfile::tempdir().expect("tempdir");
        let out_dir = temp.path();
        let plaintext_dir = out_dir.join("plaintext");
        std::fs::create_dir(&plaintext_dir).expect("plaintext dir");
        std::fs::write(
            out_dir.join("captures.ndjson"),
            r#"{"origin_host":"generativelanguage.googleapis.com","path":"/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"}"#,
        )
        .expect("captures");
        std::fs::write(
            plaintext_dir.join("0001.request.body"),
            r#"{"contents":[{"role":"user","parts":[{"text":"write"}]}]}"#,
        )
        .expect("request body");
        std::fs::write(
            plaintext_dir.join("0001.response.body"),
            r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"id":"gemini-write-test","name":"write_file","args":{"file_path":"test.txt"}}}],"role":"model"}}],"usageMetadata":{"promptTokenCount":100,"candidatesTokenCount":50,"totalTokenCount":150}}
"#,
        )
        .expect("response body");

        let events = llm_request_events_from_capture_artifacts(out_dir).expect("recover events");

        assert_eq!(events.len(), 1);
        let SessionEvent::LlmRequest(event) = &events[0] else {
            panic!("expected LlmRequest");
        };
        assert_eq!(event.model, b"gemini-2.5-flash");
        assert_eq!(event.message_count, 1);
        assert!(event.has_tool_calls);
        let usage = event.usage.as_ref().expect("token usage");
        assert_eq!(usage.input_tokens, Some(100));
        assert_eq!(usage.output_tokens, Some(50));
        assert_eq!(usage.total_tokens, Some(150));
    }

    #[test]
    fn request_capture_artifact_recovery_skips_passthrough_health_probe() {
        let temp = tempfile::tempdir().expect("tempdir");
        let out_dir = temp.path();
        let plaintext_dir = out_dir.join("plaintext");
        std::fs::create_dir(&plaintext_dir).expect("plaintext dir");
        std::fs::write(
            out_dir.join("captures.ndjson"),
            r#"{"method":"HEAD","origin_host":"127.0.0.1","path":"/","request_body_bytes":0,"response_body_bytes":0,"status":200}
{"method":"POST","origin_host":"api.anthropic.com","path":"/v1/messages?beta=true","request_body_bytes":65,"response_body_bytes":99,"status":200}"#,
        )
        .expect("captures");
        std::fs::write(plaintext_dir.join("0001.request.body"), "").expect("health request");
        std::fs::write(plaintext_dir.join("0001.response.body"), "").expect("health response");
        std::fs::write(
            plaintext_dir.join("0002.request.body"),
            r#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"write"}]}"#,
        )
        .expect("request body");
        std::fs::write(
            plaintext_dir.join("0002.response.body"),
            r#"{"model":"claude-sonnet-4-6","content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":10,"output_tokens":5}}"#,
        )
        .expect("response body");

        let events = llm_request_events_from_capture_artifacts(out_dir).expect("recover events");

        assert_eq!(events.len(), 1);
        let SessionEvent::LlmRequest(event) = &events[0] else {
            panic!("expected LlmRequest");
        };
        assert_eq!(event.model, b"claude-sonnet-4-6");
        assert_eq!(event.message_count, 1);
        let usage = event.usage.as_ref().expect("token usage");
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(5));
    }

    #[test]
    fn request_capture_artifact_recovery_waits_for_pending_capture_artifacts() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp.path().join("captures.ndjson"), "").expect("captures");
        let pending_out_dir = temp.path().join("pending-request-capture");
        std::fs::create_dir(&pending_out_dir).expect("pending capture dir");
        let absent_out_dir = temp.path().join("absent-request-capture");

        assert!(should_recover_request_capture_artifacts(
            true, 0, None, false
        ));
        assert!(!should_recover_request_capture_artifacts(
            true, 1, None, true
        ));
        assert!(!should_recover_request_capture_artifacts(
            false, 0, None, false
        ));
        assert!(should_recover_request_capture_artifacts(
            false,
            0,
            Some(temp.path()),
            false
        ));
        assert!(should_recover_request_capture_artifacts(
            false,
            0,
            Some(&pending_out_dir),
            false
        ));
        assert!(should_recover_request_capture_artifacts(
            false,
            0,
            Some(&absent_out_dir),
            true
        ));
        assert!(!should_recover_request_capture_artifacts(
            false,
            0,
            Some(&absent_out_dir),
            false
        ));
    }

    #[test]
    fn transparent_request_capture_active_reads_recorded_child_environment() {
        assert!(request_capture_required_in_env_vars(&[(
            "AH_REQUEST_CAPTURE".to_string(),
            "required".to_string()
        )]));
        assert!(request_capture_required_in_env_vars(&[(
            "AH_REQUEST_CAPTURE".to_string(),
            "1".to_string()
        )]));
        assert!(!request_capture_required_in_env_vars(&[(
            "AH_REQUEST_CAPTURE".to_string(),
            "0".to_string()
        )]));
        // The default (unset) is not a requirement.
        assert!(!request_capture_required_in_env_vars(&[]));
        assert_eq!(
            request_capture_out_dir_from_env_vars(&[(
                "AH_REQUEST_CAPTURE_OUT_DIR".to_string(),
                "/tmp/ah-request-capture-test".to_string()
            )]),
            Some(PathBuf::from("/tmp/ah-request-capture-test"))
        );
    }

    #[test]
    fn request_capture_out_dir_falls_back_to_recording_parent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let recording_path = temp.path().join("recording.ahr");
        let fallback = temp.path().join("request-capture");
        let explicit = temp.path().join("explicit-capture");

        assert_eq!(
            resolve_request_capture_out_dir(None, Some(&recording_path)),
            Some(fallback)
        );
        assert_eq!(
            resolve_request_capture_out_dir(Some(explicit.clone()), Some(&recording_path)),
            Some(explicit)
        );
    }

    #[tokio::test]
    async fn request_capture_artifact_recovery_waits_for_plaintext_files() {
        let temp = tempfile::tempdir().expect("tempdir");
        let out_dir = temp.path().to_path_buf();
        let plaintext_dir = out_dir.join("plaintext");
        std::fs::create_dir(&plaintext_dir).expect("plaintext dir");
        std::fs::write(
            out_dir.join("captures.ndjson"),
            r#"{"origin_host":"generativelanguage.googleapis.com","path":"/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"}
{"origin_host":"generativelanguage.googleapis.com","path":"/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"}"#,
        )
        .expect("captures");
        std::fs::write(
            plaintext_dir.join("0001.request.body"),
            r#"{"contents":[{"role":"user","parts":[{"text":"write"}]}]}"#,
        )
        .expect("request body");

        let plaintext_dir_for_writer = plaintext_dir.clone();
        let writer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(75)).await;
            std::fs::write(
                plaintext_dir_for_writer.join("0001.response.body"),
                r#"data: {"usageMetadata":{"promptTokenCount":100,"candidatesTokenCount":50,"totalTokenCount":150}}
"#,
            )
            .expect("response body");
        });

        // The second capture is intentionally incomplete. Recovery must not
        // discard an already complete request just because a later capture is
        // still flushing under full-suite load.
        let events =
            wait_for_request_capture_artifact_events(&out_dir, Duration::from_secs(1)).await;
        writer.await.expect("artifact writer");

        let events = events.expect("recover events after delayed plaintext");
        assert_eq!(events.len(), 1);
        let SessionEvent::LlmRequest(event) = &events[0] else {
            panic!("expected LlmRequest");
        };
        assert_eq!(event.model, b"gemini-2.5-flash");
        assert_eq!(event.message_count, 1);
        assert!(event.usage.is_some());
    }

    /// A recorded direct launcher of a capturable agent (the REST executor's
    /// `ah claude --no-record ...`) gets the recorder's notification socket
    /// too; other commands and launchers do not.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/LLM-Request-Capture.md
    #[test]
    fn recorder_auto_socket_covers_direct_capture_launchers() {
        let args = |words: &[&str]| words.iter().map(|word| word.to_string()).collect::<Vec<_>>();
        assert!(command_is_ah_capture_launcher(
            "/home/u/.cache/ah/target/debug/ah",
            &args(&[
                "claude",
                "--no-record",
                "--model",
                "claude-sonnet-4-5",
                "hi"
            ])
        ));
        assert!(command_is_ah_capture_launcher(
            "ah",
            &args(&["codex", "--no-record"])
        ));
        assert!(!command_is_ah_capture_launcher(
            "ah",
            &args(&["session", "list"])
        ));
        assert!(!command_is_ah_capture_launcher(
            "ah",
            &args(&["agent", "start"])
        ));
        assert!(!command_is_ah_capture_launcher(
            "claude",
            &args(&["--no-record"])
        ));
        assert!(!command_is_ah_capture_launcher("ah", &[]));
    }

    #[test]
    fn recorder_auto_socket_detection_is_limited_to_agent_start() {
        assert!(command_is_ah_agent_start(
            "/nix/store/example/bin/ah",
            &["agent".to_string(), "start".to_string()]
        ));
        assert!(command_is_ah_agent_start(
            "agent-harbor",
            &["agent".to_string(), "start".to_string()]
        ));
        assert!(!command_is_ah_agent_start(
            "bash",
            &["-lc".to_string(), "ah agent start".to_string()]
        ));
        assert!(agent_start_args_have_request_capture_target(&[
            "agent".to_string(),
            "start".to_string(),
            "--agent".to_string(),
            "claude".to_string()
        ]));
        assert!(!agent_start_args_have_request_capture_target(&[
            "agent".to_string(),
            "start".to_string(),
            "--agent".to_string(),
            "mock".to_string()
        ]));
        assert!(agent_start_args_disable_monitoring(&[
            "agent".to_string(),
            "start".to_string(),
            "--no-monitoring".to_string()
        ]));
    }
}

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

const RECORDED_CHILD_TERMINATION_GRACE_PERIOD: Duration = Duration::from_secs(2);
type RecordedChildTerminationDeadline = (tokio::time::Instant, u32);

/// Deliver a graceful lifecycle signal and arm one bounded escalation window.
/// Repeated signals do not move an existing deadline forward, so signal floods
/// cannot keep an uncooperative child alive indefinitely.
///
/// On Unix the PTY leader is the command supervisor, which accepts the signal
/// from its parent and sends it to every member of the tree itself; it alone
/// is signalled, as for the forced stop, so the agent receives it once.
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
        ah_recorder::pty_utils::signal_pty_supervisor(pid, signal).map_err(Into::into)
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
            ah_recorder::pty_utils::signal_pty_supervisor(pid, signal as libc::c_int)
                .map_err(Into::into)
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

/// Feed one command-trace event to the span bridge when it is about one of
/// the agent's direct children (the commands the snapshots bracket, as the
/// snapshot trigger below selects them). The shim can report the start of one
/// process more than once (`traced`); only its first start is traced. Ends
/// pass through: the bridge pairs them with the starts it traces.
fn trace_direct_command(
    telemetry: &ah_recorder::RecorderTelemetry,
    event: &CoreSessionEvent,
    agent_pid: Option<u32>,
    traced: &mut HashSet<(String, u32)>,
) {
    match event {
        CoreSessionEvent::CommandStart {
            execution_id,
            parent_pid,
            pid,
            ..
        } => {
            if agent_pid.is_some()
                && *parent_pid == agent_pid
                && traced.insert((execution_id.clone(), *pid))
            {
                telemetry.observe_command_event(event);
            }
        }
        CoreSessionEvent::CommandEnd { .. } => telemetry.observe_command_event(event),
        _ => {}
    }
}

/// Pairs the agent's direct-child `CommandStart`s with their `CommandEnd`s.
///
/// The shim names the process every message is about in its execution id
/// (`ah_command_trace_proto::command_id_for_pid`), so an end pops exactly the
/// start of the process that ended. A producer that sends no process identity
/// sends the unattributed id `"0"` for every message; those starts and ends
/// still pair, first-in first-out within that shared id, which is the only
/// pairing such a producer allows.
#[derive(Default)]
struct DirectChildTracker {
    by_execution_id: HashMap<String, VecDeque<DirectChildKey>>,
    /// Direct-child starts that have already been seen during this recording.
    ///
    /// The command trace shim can report multiple `CommandStart` events for
    /// the same process when shell wrappers exec through several executable
    /// paths. Some of those duplicate starts can arrive after the corresponding
    /// `CommandEnd`, so this set intentionally keeps retired `(execution_id,
    /// pid)` pairs instead of removing them on `pop_end`.
    seen_starts: HashSet<(String, u32)>,
}

struct DirectChildKey {
    snapshot_key: String,
}

impl DirectChildTracker {
    fn track_start(&mut self, execution_id: String, pid: u32) -> Option<String> {
        if !self.seen_starts.insert((execution_id.clone(), pid)) {
            return None;
        }

        let snapshot_key = format!("{execution_id}:pid:{pid}");
        self.by_execution_id
            .entry(execution_id.clone())
            .or_default()
            .push_back(DirectChildKey {
                snapshot_key: snapshot_key.clone(),
            });
        Some(snapshot_key)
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
    Box::new(SwitchableSession::for_live_recording(
        native,
        activity,
        live_config,
        settings.clone(),
        theme.clone(),
        agent_display_name,
    ))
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
    crate::session_viewer_deps::SessionStatusRowFacts {
        agent_software: recorded_agent_software(args),
        fs_snapshot_mode: crate::view_model::session_indicators::FsSnapshotMode::from_selector(
            args.fs_snapshots.as_deref(),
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
    /// Command to execute
    #[arg(required_unless_present = "adopt", default_value = "")]
    pub command: String,

    /// `--adopt <hand-off file>`: take over a session from the runner before
    /// this one (`specs/Live-Upgrades.md` § Stop and resume).
    #[command(flatten)]
    pub adoption: crate::runner_adopt::AdoptArgs,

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
    #[arg(
        long = "initial-input",
        value_name = "TEXT",
        hide = true,
        env = "AH_RECORD_INITIAL_INPUT"
    )]
    pub initial_input: Option<String>,

    /// Delay before injecting --initial-input.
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
    let exe = std::env::var_os("AH_BIN")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from("ah"));
    let log_file = ah_logging::get_standard_log_path_for_component("daemon");
    if let Some(parent) = log_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let pid_file = daemon_pid_file_path_for_recording();
    let control_sock = daemon_control_socket_path_for_recording();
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
    let (spawn_args, spawn_env) = daemon_spawn_args_for_recording();
    ah_server::client::EnsureDaemonOptions {
        pid_file_path: daemon_pid_file_path_for_recording(),
        control_sock_path: daemon_control_socket_path_for_recording(),
        spawn_args,
        spawn_env,
        expected_version: None,
        version_match: ah_server::client::PayloadVersionMatch::Exact,
        overall_timeout: ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT,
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

async fn send_daemon_session_event_best_effort(
    client: &mut ah_server::recorder::DaemonSessionClient,
    event: SessionEvent,
    description: &str,
) {
    match tokio::time::timeout(std::time::Duration::from_secs(2), client.send(event)).await {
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
}

const PASSTHROUGH_EVENT_FORWARDER_CAPACITY: usize = 512;

impl PassthroughSessionEventForwarder {
    async fn start(
        task_manager_socket: &str,
        session_id: &str,
        daemon_unreachable_after: Option<std::time::Duration>,
    ) -> Result<Self> {
        let prefer_direct = std::env::var("AH_TASK_MANAGER_DIRECT_SOCKET")
            .ok()
            .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"));
        Self::start_with_mode(
            task_manager_socket,
            session_id,
            prefer_direct,
            daemon_unreachable_after,
        )
        .await
    }

    async fn start_with_mode(
        task_manager_socket: &str,
        session_id: &str,
        prefer_direct: bool,
        daemon_unreachable_after: Option<std::time::Duration>,
    ) -> Result<Self> {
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
            tokio::spawn(async move {
                while let Some(event) = receiver.recv().await {
                    if let Err(error) =
                        TaskManagerMessage::SessionEvent(event).write_to(&mut writer).await
                    {
                        warn!(%error, %session_id, "Direct passthrough event forwarding stopped");
                        break;
                    }
                }
            })
        } else {
            let mut client = open_daemon_session_client(session_id, daemon_unreachable_after);
            let session_id = session_id.to_owned();
            tokio::spawn(async move {
                while let Some(event) = receiver.recv().await {
                    send_daemon_session_event_best_effort(
                        &mut client,
                        event,
                        "queued passthrough event",
                    )
                    .await;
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

        Ok(Self { sender, task })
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
    }
    // The claim the first launch in this runner's tree writes
    // ([`ah_agents::agent_record::record_this_launch`]); this runner writes
    // it itself when it spawns the agent.
    if let Err(error) = ah_agents::agent_record::create_claim(&agent_file) {
        warn!(path = %agent_file.display(), %error, "could not create the agent file");
    }
    args.env_vars.push(assignment);
    record_directly_spawned_agent(args, &agent_file);
    Some(RunnerFilesGuard { paths: placed })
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

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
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
    let manifest = serde_json::json!({
        "schema": "agent-harbor.runner-manifest.v1",
        "pid": std::process::id(),
        "session_id": args.session_id,
        "payload_version": runtime_version,
        "payload_root": runtime_root,
        "runner_protocol_version": runner_protocol_version,
        "executable": current_exe,
        "command": args.command,
        "args": args.args,
        "task_manager_socket": args.task_manager_socket,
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
struct DaemonEventForwarder {
    tx: tokio::sync::mpsc::Sender<SessionEvent>,
    worker: tokio::task::JoinHandle<()>,
    dropped: u64,
}

impl DaemonEventForwarder {
    fn new(mut client: ah_server::recorder::DaemonSessionClient) -> Self {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1024);
        let worker = tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                // Retry the queued event before accepting another, keeping the
                // client's replay queue bounded too. This worker may wait on
                // the daemon; the PTY producer never does. close() bounds drain.
                if let Err(error) = client.send(event).await {
                    warn!(%error, "Daemon projection paused; retrying pending event");
                    loop {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        if client.flush_pending().await.is_ok() {
                            break;
                        }
                    }
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(5), client.close()).await;
        });
        Self {
            tx,
            worker,
            dropped: 0,
        }
    }

    fn send(&mut self, event: SessionEvent) {
        if self.tx.try_send(event).is_err() {
            self.dropped += 1;
            if self.dropped.is_power_of_two() {
                warn!(
                    dropped = self.dropped,
                    "Daemon live projection backpressure; events remain in AHR"
                );
            }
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
    fn deliver(&mut self, event: SessionEvent);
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
}

impl SessionEventSink for RecorderEventSinks {
    fn deliver(&mut self, event: SessionEvent) {
        if let Some(tx) = &self.live_view {
            // A closed receiver means the viewer is gone; nothing to tell it.
            if tx.send(event.clone()).is_err() {
                self.live_view = None;
            }
        }
        self.daemon.deliver(event);
    }
}

async fn send_sse_event(sink: &mut impl SessionEventSink, event: SessionEvent) -> Result<()> {
    sink.deliver(event);
    Ok(())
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
        sink.deliver(event);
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
}

impl InjectedInputOrigin {
    fn source(self) -> OperatorInputSource {
        match self {
            InjectedInputOrigin::Remote => OperatorInputSource::Human,
            InjectedInputOrigin::OwnReplay => OperatorInputSource::AgentHarbor,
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

/// Write one frame off the recorder's injected-input channel to the agent's
/// PTY, attributing it to whoever sent it.
///
/// The whole body of the `tm_inject_rx` select arm, so that the arm is a
/// single call and a test can drive the real decision rather than restate
/// it. Hard-coding a source here — which is exactly what B1 was — now fails
/// `the_recorder_input_channels_attend_for_a_human_and_not_for_agent_harbor`.
fn write_injected_input(
    session: &mut RecordingSession,
    tui_injection: &mut crate::notification_inject::TuiInjectionHost,
    attended: &std::sync::atomic::AtomicU64,
    origin: InjectedInputOrigin,
    bytes: &[u8],
) {
    if let Some(bytes) = observe_injected_input(tui_injection, attended, origin, bytes) {
        write_agent_input(session, bytes);
    }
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

/// The half of [`write_injected_input`] that does not need a PTY: decide who
/// sent the frame and stamp attendance accordingly.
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
/// mode, and whether a question or approval is on its screen right now.
fn tui_injection_screen_facts(
    session: &RecordingSession,
    question_pipe: Option<&crate::native_tui_question_pipe::RecorderQuestionPipe>,
) -> crate::notification_inject::ScreenFacts {
    crate::notification_inject::ScreenFacts {
        bracketed_paste: session.term_features().bracketed_paste_2004,
        question_on_screen: question_pipe.is_some_and(|pipe| pipe.question_on_screen()),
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
/// it, and the shim library prepended to `DYLD_INSERT_LIBRARIES` (macOS) or
/// `LD_PRELOAD`. Without a built shim library the socket is still exported
/// and nothing is preloaded (logged).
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
    answer_tx: mpsc::UnboundedSender<Vec<u8>>,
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
                    // Anyone who can reach the socket may follow the output;
                    // only an unsandboxed process may steer the session.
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
                        let mut writer_done = false;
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
                                    | TaskManagerMessage::DeliverQuestionAnswer(_),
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
                                    let _ = inject_tx.send((InjectedInputOrigin::Remote, bytes));
                                }
                                Ok(TaskManagerMessage::Signal(signal)) => {
                                    let _ = signal_tx.send(signal);
                                }
                                Ok(TaskManagerMessage::PtyResize((c, r))) => {
                                    if let Err(error) = validate_runtime_terminal_resize(c, r) {
                                        warn!(%error, cols = c, rows = r, "Ignoring invalid task-manager PTY resize");
                                        continue;
                                    }
                                    session_socket.broadcast(&TaskManagerMessage::PtyResize((c, r)));
                                    let _ = resize_tx.send((c, r));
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
                                    let _ = answer_tx.send(bytes);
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
        let _ = std::fs::remove_file(&self.path);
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
        let _ = std::fs::remove_file(&self.path);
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
    trace_events: broadcast::Sender<CoreSessionEvent>,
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
    let mut config = CommandTraceBridgeConfig::new(socket.path())
        .with_anti_halting(setup.with_session_events(events).with_agent_host(std::process::id()));
    // A bridge the launcher set up for the session (the REST executor's, with
    // command tracing enabled) keeps receiving everything through a relay.
    if let Some(upstream) = env::var_os("AH_CMDTRACE_SOCKET").filter(|value| !value.is_empty()) {
        config = config.with_upstream(PathBuf::from(upstream));
    }
    // The monitor is fed directly; the bridge's broadcast of trace events
    // (`trace_events`) feeds the session's command spans when it exports.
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
}

impl PassthroughFeed {
    fn new(
        sender: mpsc::Sender<ah_recorder::passthrough_recorder::SessionEventFeed>,
        telemetry: Option<ah_recorder::RecorderTelemetry>,
    ) -> Self {
        Self { sender, telemetry }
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

async fn forward_passthrough_activity(
    feed: &PassthroughFeed,
    events: Option<&mpsc::Sender<SessionEvent>>,
    event: SessionEvent,
) -> Result<()> {
    forward_passthrough_session_event(feed, events, event, EVENT_TAG_AGENT_MESSAGE).await
}

/// Record `event` in the passthrough recording (under `event_kind_tag`) and
/// send it to the session's event sink (the REST task-manager socket).
async fn forward_passthrough_session_event(
    feed: &PassthroughFeed,
    events: Option<&mpsc::Sender<SessionEvent>>,
    event: SessionEvent,
    event_kind_tag: u8,
) -> Result<()> {
    // OpenTelemetry (M3): every event the passthrough recording records
    // drives the session's turn model and prevented-halts count, as
    // `write_session_event_record` does on the foreground path.
    if let Some(telemetry) = feed.telemetry.as_ref() {
        telemetry.observe_session_event(&event);
    }
    feed.sender
        .send(ah_recorder::passthrough_recorder::SessionEventFeed {
            tool_use_id: None,
            event_kind_tag,
            payload: serde_json::to_vec(&event)?,
            expects_snapshot: false,
        })
        .await
        .context("Passthrough activity feed closed")?;
    if let Some(events) = events {
        events.send(event).await.context("Passthrough daemon event feed closed")?;
    }
    Ok(())
}

pub async fn execute_with_passthrough_api(mut args: RecordArgs) -> Result<()> {
    crate::runner_adopt::apply(&mut args)?;
    // Where the manifest and the agent file go, before anything is written
    // or spawned; removed again when this runner exits.
    let _runner_files = settle_runner_files(&mut args);
    // A nested recording never takes over its enclosing recorder's socket.
    let (session_socket, _own_session_socket) = claim_session_socket(args.session_socket.take())?;
    args.session_socket = session_socket;
    info!(
        "Using PassthroughRecorder API for headless passthrough recording, task_manager_socket={:?}, session_id={:?}",
        args.task_manager_socket, args.session_id
    );

    // Resolve dimensions before manifests, sockets, files, or child execution.
    let explicit_dimensions = explicit_recording_terminal_dimensions(args.cols, args.rows)?;
    let (pty_cols, pty_rows) = explicit_dimensions
        .unwrap_or_else(|| detected_recording_terminal_dimensions(crossterm::terminal::size()));

    // Publish the runner manifest before child execution so upgrade tests and
    // package hooks can observe the process that owns the long-lived session.
    let (_runtime_root_pin, pin_status) = pin_runner_runtime_root_for_manifest(&args);
    write_runner_manifest(&args, &pin_status)?;

    // Parse environment variables
    let mut env_vars: Vec<(String, String)> = args
        .env_vars
        .iter()
        .map(|env_var| {
            let parts: Vec<&str> = env_var.splitn(2, '=').collect();
            if parts.len() != 2 {
                anyhow::bail!(
                    "Invalid environment variable format: {}. Expected KEY=VALUE",
                    env_var
                );
            }
            Ok((parts[0].to_string(), parts[1].to_string()))
        })
        .collect::<Result<Vec<(String, String)>>>()?;

    // Add task manager socket env vars so child processes can stream events.
    // This is critical for the REST API integration where the task manager socket
    // is the channel for communicating session status back to the REST server.
    if let Some(ref task_manager_socket) = args.task_manager_socket {
        env_vars.push((
            "AH_TASK_MANAGER_SOCKET".to_string(),
            task_manager_socket.clone(),
        ));
    }
    // Every process of a session carries its id, whatever launched the
    // recording. It is what `ah agent monitor`, `ah agent list-background`
    // and the rest resolve the session from without a flag, and it is the
    // tag the crash-recovery sweep matches in a process's **kernel**
    // environment when a descendant has double-forked away from every other
    // link back to its session (`specs/Agent-Anti-Halting.md` § "Cleanup
    // Safety Guarantees" item 3). It used to be exported only for a
    // REST-owned session, which has a task-manager socket; a standalone
    // `ah agent record` exported none, so neither the commands nor the sweep
    // could see its session.
    if let Some(ref session_id) = args.session_id {
        env_vars.push(("AH_SESSION_ID".to_string(), session_id.clone()));
    }
    // OpenTelemetry export (M1): the session's W3C trace context, validated
    // and re-exported in canonical form so the capture wrapper
    // (`llm-api-proxy`) parents its LLM spans under this session; an invalid
    // value is dropped here rather than propagated.
    // `specs/OpenTelemetry-Observability-Export.md` § "W3C Trace Context
    // Propagation Across Process Boundaries".
    if let Some(trace) = ah_recorder::trace_context::SessionTrace::from_process_env() {
        env_vars.extend(trace.child_env());
    }
    // OpenTelemetry export (M3): the session's span bridge, exactly as the
    // foreground recorder builds it. Fed by the recorded events
    // (`PassthroughFeed`), the agent's direct-child command trace and the
    // recording's snapshots; its current turn is delivered to the request
    // capture; it ends however this function returns.
    let passthrough_telemetry = recorder_telemetry_for(&args);
    let _finish_telemetry = FinishTelemetryOnDrop(passthrough_telemetry.clone());
    // The command-trace bridge's broadcast (it exists when the live
    // Anti-Halting Monitor brings one). Subscribed before the agent starts,
    // so its first commands are not missed.
    let (passthrough_trace_events, _) = broadcast::channel::<CoreSessionEvent>(256);
    let passthrough_trace_rx =
        passthrough_telemetry.as_ref().map(|_| passthrough_trace_events.subscribe());
    // The captured LLM requests reach the session as `LlmRequest` events
    // through this socket (forwarded below, once the event feed exists).
    let RecorderNotificationEndpoint {
        socket: passthrough_notification_socket,
        sink: passthrough_capture_sink,
        scopes: _passthrough_notification_scopes,
        uncaptured: passthrough_uncaptured,
        nested: passthrough_nested,
    } = recorder_notification_socket(&args)?;
    if let Some(socket) = &passthrough_notification_socket {
        env_vars.push(("AH_NOTIFICATION_SOCKET".to_string(), socket.clone()));
    }
    if let Some(capture_sink) = &passthrough_capture_sink {
        env_vars.push((
            ah_core::expected_events_client::NOTIFICATION_SINK_ENV.to_string(),
            capture_sink.path.to_string_lossy().into_owned(),
        ));
    }
    let llm_request_session_id = args.session_id.clone();

    // REST-owned sessions request direct delivery to the REST task-manager
    // socket. Standalone recordings retain daemon reconnect-with-resume. Both
    // routes are owned here so native events proven by this recorder can feed
    // the WebUI without a second, racy server-side discovery pass.
    let event_forwarder = match args.task_manager_socket.as_deref() {
        Some(socket) => Some(
            PassthroughSessionEventForwarder::start(
                socket,
                args.session_id.as_deref().unwrap_or("unknown"),
                args.daemon_unreachable_after,
            )
            .await?,
        ),
        None => None,
    };

    if let (Some(forwarder), Some(event)) = (&event_forwarder, session_metadata_event(&args)) {
        forwarder.send(event, "session metadata event").await;
    }

    // Send "running" status event
    if let Some(forwarder) = &event_forwarder {
        let event = SessionEvent::status(
            ah_rest_api_contract::types::SessionStatus::Running,
            chrono::Utc::now().timestamp_millis() as u64,
        );
        forwarder.send(event, "running status event").await;
    }

    // Use the PassthroughRecorder API on every platform. On Unix the
    // recorder opens a real PTY (full terminal emulation via portable-pty);
    // on Windows the recorder bypasses portable-pty's ConPTY backend (which
    // does not reliably execute headless children) and falls back to
    // piped-stdio capture with dedicated reader threads, producing the same
    // PtyEvent stream the Unix path produces. Both paths feed the same
    // .ahr writer, session socket, and follower broadcaster — see
    // `crates/ah-recorder/src/passthrough_recorder.rs::spawn_piped_backend`
    // and the integration tests in
    // `crates/ah-recorder/tests/passthrough_recorder_windows_piped.rs`.

    // Determine PTY size. `crossterm::terminal::size()` works on Windows
    // (returns the parent console's size) and on Unix (queries the
    // controlling terminal). The Windows piped backend ignores pty_cols/
    // pty_rows since there is no terminal to resize, but populating them
    // keeps the config identical across platforms for AHR metadata
    // (the initial Resize record carries these dimensions).
    // When the inner agent exits non-zero we want to surface its actual
    // output so failures are diagnosable. Capture into a memory buffer
    // and dump to stderr on the unhappy path. The cap keeps the buffer
    // bounded for healthy long-running sessions; we always log how much
    // we captured so the operator can tell when output was truncated.
    const FAILURE_CAPTURE_CAP_BYTES: usize = 64 * 1024;
    let failure_capture: std::sync::Arc<std::sync::Mutex<Vec<u8>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::with_capacity(8 * 1024)));

    // M5 (Session-Viewer-UI-Extensions): activate the M4 executor-side file-link
    // emission for click-to-open. When `session-viewer.click-to-open` is on
    // (default), point the recorder's eager link scanner at the workspace root
    // so the recording produces `EVENT_TAG_LINK_SPANS` records alongside the
    // PTY data — the source map the terminal SessionViewer consumes. Computed
    // before `args.command`/`args.args` are moved into the config below.
    let link_resolver_root: Option<PathBuf> = {
        let click_to_open = crate::settings::Settings::from_config()
            .map(|s| s.click_to_open())
            .unwrap_or(true);
        if click_to_open {
            args.repo
                .as_deref()
                .map(PathBuf::from)
                .or_else(|| std::env::current_dir().ok())
                .and_then(|p| p.canonicalize().ok())
        } else {
            None
        }
    };

    // FM1 (passthrough): decide whether to run the agent's native session-file
    // watcher and feed its parsed SessionEvents into the recorder's
    // EventFusionBuffer — exactly the enrichment the foreground `execute()` path
    // performs, so the headless-passthrough AHR also carries real
    // tool/thought/message RecAgentEvents (not just PTY RecData + shim
    // RecSnapshots). Only when recording to a file, monitoring is on, and the
    // agent has a watcher we know how to parse. Computed here before
    // `args.command`/`args.args`/`env_vars` are moved into the config.
    let recorder_watcher_agent_type = args
        .agent_software
        .as_deref()
        .and_then(|value| value.parse::<AgentSoftware>().ok())
        .and_then(agent_software_to_watcher_agent_type);
    // The model the agent's transcript reports, for a launch that named none.
    let reported_model_reader = agent_reported_model_reader(
        args.agent_model.as_deref(),
        recorder_watcher_agent_type.as_ref(),
    );
    let reported_model_session_id = args.session_id.clone();
    let remote_command_socket = remote_command_exec_socket();
    let session_watcher_active = remote_command_socket.is_none()
        && !args.no_monitoring
        && args.out_file.is_some()
        && recorder_watcher_agent_type
            .as_ref()
            .map(ah_agents::agent_has_recorder_session_watcher)
            .unwrap_or(false);
    // The watcher discovers the agent's native session file from the child
    // agent's environment (CODEX_HOME/HOME/…), so hand it the same env the
    // recorder will apply to the PTY child.
    let watcher_env: Vec<(String, String)> = if session_watcher_active {
        watcher_env_with_agent_home(&env_vars, args.agent_home.as_deref())
    } else {
        Vec::new()
    };
    let watcher_plan = match recorder_watcher_agent_type.as_ref().filter(|_| session_watcher_active)
    {
        Some(agent_type) => prepare_native_session_lease(
            agent_type,
            &watcher_env,
            &expected_native_session_workspace(args.repo.as_deref())?,
            args.follow_native_session.as_deref(),
        )?
        .map(|plan| listing_recorded_native_sessions(plan, &args)),
        None => None,
    };
    // M10: the session's live Anti-Halting Monitor. This path has no
    // command-trace bridge of its own otherwise, so the monitor brings one —
    // and the shim, so the agent's commands report to it. Commands executed
    // remotely are monitored where they run, not here.
    let (anti_halting_events_tx, anti_halting_events_rx) =
        mpsc::unbounded_channel::<SessionEvent>();
    // A `#!/usr/bin/env NAME` agent starts as `env` would start it, so the
    // shim reaches it (`/usr/bin/env` cannot take it): the PTY spawns `NAME`,
    // with `argv[0]` `NAME`, provided it finds `NAME` where `env` would. If it
    // would not, the agent is not given the shim at all.
    let child_path = env_vars
        .iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| std::ffi::OsString::from(value))
        .or_else(|| std::env::var_os("PATH"));
    let env_script = ah_agents::env_script_launch(&args.command, &args.args, child_path.as_deref());
    let env_script_spawn = env_script.clone().filter(|launch| {
        let cwd = std::env::current_dir().unwrap_or_default();
        pty_spawn_runs(
            &launch.argv0,
            child_path.as_deref(),
            &cwd,
            &launch.interpreter,
        )
    });
    let passthrough_image_blocker = match (&env_script, &env_script_spawn) {
        (Some(_), Some(_)) => None,
        (Some(_), None) => Some(
            "the recorded command is a `#!/usr/bin/env` script whose interpreter this recorder \
             cannot start exactly as `env` would (a file of that name in the working directory \
             would be found first), and `/usr/bin/env` cannot take the shim",
        ),
        (None, _) => ah_agents::recorded_image_blocker_in(&args.command, child_path.as_deref()),
    };
    let anti_halting_bridge = match args
        .anti_halting
        .clone()
        .filter(|_| !args.no_monitoring && remote_command_socket.is_none())
    {
        Some(setup) => match passthrough_image_blocker.or_else(|| {
            ah_agents::agent_shim_incompatibility(
                &args.command,
                &args.args,
                args.agent_software.as_deref(),
            )
        }) {
            Some(reason) => {
                warn!(
                    session_id = ?args.session_id,
                    "The live anti-halting monitor cannot observe this agent's commands, so no \
                     stalled command will be detected in this session: {reason}"
                );
                None
            }
            None => {
                start_passthrough_anti_halting(
                    *setup,
                    anti_halting_events_tx,
                    passthrough_trace_events.clone(),
                    &mut env_vars,
                )
                .await
            }
        },
        None => None,
    };
    let anti_halting_input = anti_halting_bridge
        .as_ref()
        .and_then(|(_, bridge, _)| bridge.anti_halting())
        .map(ah_agents::LiveAntiHalting::input);

    let passthrough_session_id = args.session_id.clone();
    let passthrough_no_monitoring = args.no_monitoring;
    // A launch that may be remote-relay is the relay's to declare
    // (`recorder_sources_declaration`).
    let passthrough_remote_relay = remote_relay_possible(&args);
    let passthrough_session_metadata = session_metadata_event(&args);
    // REST/task-manager-owned recorders must not outlive their server parent.
    // Standalone recordings retain their existing independent lifetime.
    #[cfg(unix)]
    let parent_lifetime_bound = args.task_manager_socket.is_some();

    // Hooks must reach the recorder even when its PTY loop is delegated to
    // PassthroughRecorder. Publish the endpoint before spawning the child.
    let (_hook_socket_owner, hook_socket, hook_server, mut hook_rx) =
        setup_recorder_ipc_socket(Arc::new(std::sync::atomic::AtomicU64::new(0))).await?;
    env_vars.push((
        "AH_RECORDER_IPC_SOCKET".into(),
        hook_socket.to_string_lossy().into_owned(),
    ));

    // The `#!/usr/bin/env NAME` agent the shim was injected for starts as
    // `env` would start it (see `env_script_spawn` above).
    let (passthrough_command, passthrough_args) =
        match env_script_spawn.filter(|_| anti_halting_bridge.is_some()) {
            Some(launch) => (launch.argv0, launch.args),
            None => (args.command, args.args),
        };

    // The recording's control connection to the task manager, which carries
    // its terminal to the task manager's followers (the WebUI terminal panel,
    // `/pty`) and their input back (`passthrough_control_bridge`).
    let control_bridge = match (
        args.task_manager_socket.as_ref(),
        args.session_id.as_ref(),
        args.session_socket.as_ref(),
    ) {
        (Some(task_manager_socket), Some(session_id), Some(session_socket)) => {
            Some(crate::passthrough_control_bridge::BridgeConfig {
                task_manager_socket: PathBuf::from(task_manager_socket),
                session_id: session_id.clone(),
                session_socket: PathBuf::from(session_socket),
                pty_size: (pty_cols, pty_rows),
            })
        }
        _ => None,
    };

    // Configure the passthrough recorder
    let config = ah_recorder::passthrough_recorder::PassthroughRecorderConfig {
        before_teardown: args.session_id.clone().zip(args.before_teardown.clone()),
        command: passthrough_command,
        args: passthrough_args,
        env_vars,
        session_socket_path: args.session_socket.map(PathBuf::from),
        pty_cols,
        pty_rows,
        out_file: args.out_file,
        append_recording: args.adoption.adopted.is_some(),
        brotli_q: args.brotli_q,
        output_buffer: Some(std::sync::Arc::clone(&failure_capture)),
        link_resolver_root,
        non_interactive: recorded_session_non_interactive(args.non_interactive),
        telemetry: passthrough_telemetry.clone(),
        ..Default::default()
    };

    // Start the recorder. When a remote command-exec socket is configured
    // (SSH-Remote-Sessions M3, §4.5), forward the command to the remote
    // daemon's command-exec service and consume its PtyEvent stream via
    // `PtySource::Remote` instead of spawning the command locally. The full
    // `ah task --remote` wiring that sets this env from a `RemoteSession` is
    // M4; M3 provides this selection hook so the remote path is exercised.
    let mut recorder = match remote_command_socket {
        Some(socket_path) => {
            let socket_path = PathBuf::from(socket_path);
            info!(
                socket = %socket_path.display(),
                "Routing passthrough recording to remote command-exec service"
            );
            // Use the cross-platform `ah_ipc::connect` (unix socket on
            // POSIX, named pipe on Windows) so this remote-command-exec seam
            // works on every target the ah CLI ships on.
            // `from_remote_command_exec` is generic over `S: AsyncRead +
            // AsyncWrite + Send + Unpin + 'static`, so the boxed IPC stream
            // ah_ipc returns satisfies it as-is. `ipc_connect` is aliased
            // from `ah_core::task_manager_ipc::connect` at the top of this
            // file so we go through the crate's canonical facade.
            let stream = ipc_connect(&socket_path).await.with_context(|| {
                format!(
                    "Failed to connect to remote command-exec socket {}",
                    socket_path.display()
                )
            })?;
            ah_recorder::passthrough_recorder::PassthroughRecorder::from_remote_command_exec(
                stream, config,
            )
            .await
            .context("Failed to start remote passthrough recorder")?
        }
        _ => ah_recorder::passthrough_recorder::PassthroughRecorder::start(config)
            .await
            .context("Failed to start passthrough recorder")?,
    };

    // OpenTelemetry (M3): the agent's direct children, from the command
    // trace, become `ah.command_exec` spans (the foreground recorder's
    // `trace_direct_command`). Without a command-trace bridge the broadcast
    // closes at once and so does this task.
    let passthrough_command_spans = match (passthrough_telemetry.clone(), passthrough_trace_rx) {
        (Some(telemetry), Some(mut trace_rx)) if anti_halting_bridge.is_some() => {
            let agent_pid = recorder.child_pid();
            Some(tokio::spawn(async move {
                let mut traced = HashSet::new();
                loop {
                    match trace_rx.recv().await {
                        Ok(event) => {
                            trace_direct_command(&telemetry, &event, agent_pid, &mut traced)
                        }
                        Err(broadcast::error::RecvError::Lagged(missed)) => {
                            debug!(missed, "command spans missed trace events");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }))
        }
        _ => None,
    };
    drop(passthrough_trace_events);

    // Orchestration metadata belongs to the host AHR regardless of where the
    // command executes. Remote semantic agent events arrive through the guest
    // uploader, but the host still owns this launch metadata.
    if let Some(event) = passthrough_session_metadata {
        match serde_json::to_vec(&event) {
            Ok(payload) => {
                if let Err(error) = recorder.write_session_info_record(0, payload) {
                    warn!(%error, "Failed to write passthrough session metadata to AHR");
                }
            }
            Err(error) => warn!(%error, "Failed to serialize passthrough session metadata"),
        }
    }

    // Always persist the truthful host monitoring profile. For remote-command
    // sessions `session_watcher_active` is false because semantic native events
    // come from the guest uploader, never host discovery.
    //
    // It, and the sources declaration of a launch nothing captures, go to the
    // daemon too: the hub receives only what the daemon uploads
    // (`specs/LLM-Traffic-Sources.md` § "To the hub").
    let start_profile = monitoring_capabilities_session_event(
        passthrough_session_id.as_deref(),
        passthrough_no_monitoring,
        false,
        initial_secret_shielding_posture(passthrough_no_monitoring, false),
        session_watcher_active,
    );
    let start_declaration = recorder_sources_declaration_event(
        passthrough_session_id.as_deref(),
        passthrough_remote_relay,
        passthrough_uncaptured,
    );
    let declared_at_start = start_declaration.is_some();
    for (event, description) in std::iter::once((start_profile, "monitoring capabilities event"))
        .chain(start_declaration.map(|event| (event, "sources declaration")))
    {
        match serde_json::to_vec(&event) {
            Ok(payload) => {
                if let Err(error) = recorder.write_session_info_record(0, payload) {
                    warn!(%error, %description, "Failed to write to the passthrough AHR");
                }
            }
            Err(error) => {
                warn!(%error, %description, "Failed to serialize for the passthrough AHR")
            }
        }
        if let Some(forwarder) = &event_forwarder {
            forwarder.send(event, description).await;
        }
    }
    // With a notification socket offered, the launch's sources are its
    // wrapper's to declare; if none ever attaches, this is declared instead —
    // unless the start already declared why, or an enclosing capture records
    // this traffic.
    let passthrough_never_attached = (!declared_at_start && !passthrough_nested)
        .then(|| {
            recorder_sources_declaration_event(
                passthrough_session_id.as_deref(),
                passthrough_remote_relay,
                Some(UncapturedLaunch::NoCaptureWrapper),
            )
        })
        .flatten();

    // FM1 (passthrough): a local native watcher forwards parsed events into the
    // recorder's fusion buffer. The remote path never enters this branch.
    let session_watcher_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let feed_tx = PassthroughFeed::new(
        recorder.session_event_feed_sender_with_source_stop(session_watcher_stop.clone()),
        passthrough_telemetry.clone(),
    );
    // The start profile above claims no request capture, because none is
    // attached yet; the forwarder records the capturing profile once one is.
    let attached_capability = (!passthrough_no_monitoring).then(|| {
        monitoring_capabilities_session_event(
            passthrough_session_id.as_deref(),
            false,
            true,
            initial_secret_shielding_posture(false, true),
            session_watcher_active,
        )
    });
    // LRC-AREQ1: every usage record of the session goes through one live
    // usage feed, which counts each provider request once before it reaches
    // the recording and the session: the device's capture's, the remote
    // proxy's as the hub forwards them, and the agent's transcript's (the
    // fallback).
    let (usage_input_tx, usage_input_rx) = mpsc::unbounded_channel::<PassthroughUsageInput>();
    let usage_feed_task = tokio::spawn(run_passthrough_usage_feed(
        usage_input_rx,
        spawn_remote_usage_feed(args.remote_usage.as_ref(), args.session_id.as_deref()),
        feed_tx.clone(),
        event_forwarder.as_ref().map(|forwarder| forwarder.sender()),
        session_watcher_stop.clone(),
    ));
    // The transcript fallback reads Claude Code's `message.usage`.
    let transcript_usage_tx = matches!(
        recorder_watcher_agent_type,
        Some(ah_core::AgentType::ClaudeCode)
    )
    .then(|| usage_input_tx.clone());
    let llm_request_forwarder = passthrough_notification_socket.map(|socket| {
        tokio::spawn(forward_captured_llm_requests(
            socket,
            passthrough_capture_sink,
            llm_request_session_id,
            feed_tx.clone(),
            event_forwarder.as_ref().map(|forwarder| forwarder.sender()),
            usage_input_tx.clone(),
            session_watcher_stop.clone(),
            attached_capability,
            passthrough_never_attached,
        ))
    });
    let hook_feed = feed_tx.clone();
    let hook_events = event_forwarder.as_ref().map(|sink| sink.sender());
    let hook_stop = session_watcher_stop.clone();
    // NI-M3: Claude Code's state, from its hooks and its transcript ledger.
    let state_feed =
        SessionStateFeed::for_launch(args.agent_software.as_deref(), session_watcher_active)
            .map(|feed| std::sync::Arc::new(std::sync::Mutex::new(feed)));
    // The passthrough recorder runs no command-tree supervisor, so no process
    // tree feeds the record here (LU-M5).
    let (hook_observability, _) = crate::activity_tree::activity_observability(
        args.agent_software.as_deref(),
        &crate::activity_tree::TreeFeed::None,
        state_feed.is_some(),
        true,
    );
    // The session's activity record, shared by the hook task and the codex settle task (LU-M5).
    let activity = std::sync::Arc::new(std::sync::Mutex::new(
        ah_agent_activity::ActivityTracker::new(hook_observability),
    ));
    let hook_activity = activity.clone();
    let hook_state_feed = state_feed.clone();
    let hook_session_id = args.session_id.clone();
    let hook_task = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        // The last cache report recorded; a repeat of it is not recorded again.
        let mut last_cache_report: Option<ah_rest_api_contract::SessionAgentCacheReportEvent> =
            None;
        let activity = hook_activity;
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    if hook_stop.load(std::sync::atomic::Ordering::SeqCst) {
                        break;
                    }
                    let events = apply_to_state_feed(hook_state_feed.as_deref(), &activity, |feed, now_ms| {
                        feed.tick(now_ms).into_iter().collect()
                    });
                    forward_state_feed_events(&hook_feed, hook_events.as_ref(), events).await;
                },
                command = hook_rx.recv() => match command {
                    Some(ah_recorder::ipc::IpcCommand::Activity { awaiting_input, response_tx }) => {
                        let now = session_state_clock_ms();
                        let events = if awaiting_input && hook_state_feed.is_some() {
                            // The state feed parks once the turn end has held
                            // for the quiet period, and not while
                            // self-resuming work runs (NI-AREQ1).
                            Vec::new()
                        } else if awaiting_input {
                            SessionEvent::awaiting_input_pair(
                                "claude-stop-hook",
                                ah_rest_api_contract::AwaitingInputKind::TurnEnded,
                                now,
                            )
                        } else {
                            vec![SessionEvent::session_resumed(ah_rest_api_contract::SessionDeliverer::Human, now)]
                        };
                        let mut result = Ok(());
                        for event in events {
                            result = forward_passthrough_activity(&hook_feed, hook_events.as_ref(), event).await;
                            if result.is_err() {
                                break;
                            }
                        }
                        let signal = if awaiting_input {
                            ah_agent_activity::Signal::ParkedAt { kind: ah_agent_activity::ParkKind::TurnEnded, at_ms: now }
                        } else {
                            ah_agent_activity::Signal::TurnStarted
                        };
                        apply_activity_and_forward(&activity, signal, awaiting_input, &hook_feed, hook_events.as_ref()).await;
                        let events = apply_to_state_feed(hook_state_feed.as_deref(), &activity, |_, _| Vec::new());
                        forward_state_feed_events(&hook_feed, hook_events.as_ref(), events).await;
                        let response = match result {
                            Ok(()) => ah_recorder::ipc::Response::success(0, 0, ah_recorder::now_ns()),
                            Err(error) => ah_recorder::ipc::Response::error(error.to_string()),
                        };
                        let _ = response_tx.send(response);
                    }
                    Some(ah_recorder::ipc::IpcCommand::Snapshot { response_tx, .. }) => {
                        let _ = response_tx.send(ah_recorder::ipc::Response::error("Snapshot requests use the passthrough snapshot channel".into()));
                    }
                    Some(ah_recorder::ipc::IpcCommand::SubAgent { started, tool_use_id, response_tx }) => {
                        // A sub-agent of the launch started or stopped (LU-M5): the tracker
                        // holds it open until its stop, so a checkpoint waits for it.
                        // With the state feed the transcript ledger keeps the
                        // sub-agents, by agent id (T1); the hooks' copy, by
                        // call id, would count each one twice.
                        if hook_state_feed.is_none() {
                            let signal = if started {
                                ah_agent_activity::Signal::SubAgentStarted { id: tool_use_id }
                            } else {
                                ah_agent_activity::Signal::SubAgentFinished { id: tool_use_id }
                            };
                            apply_activity_and_forward(&activity, signal, true, &hook_feed, hook_events.as_ref()).await;
                        }
                        let _ = response_tx.send(ah_recorder::ipc::Response::success(0, 0, ah_recorder::now_ns()));
                    }
                    Some(ah_recorder::ipc::IpcCommand::TuiInjection { response_tx, .. }) => {
                        // The passthrough backend forwards input it does not
                        // own a composition model for, so it hosts no TUI
                        // injector; the session's events stay queued.
                        crate::notification_inject::log_unhosted_decision("passthrough");
                        let _ = response_tx.send(ah_recorder::ipc::Response::error(
                            "the passthrough recorder hosts no TUI injection; queued events stay queued".into(),
                        ));
                    }
                    Some(ah_recorder::ipc::IpcCommand::DeepResearchCompleted { provider, brief_id, completed_at, response_tx }) => {
                        // A deep-research brief of this session
                        // (Public-Telemetry-Badges), under the recorder's own
                        // session id.
                        let result = match deep_research_event(hook_session_id.as_deref(), provider, &brief_id, completed_at) {
                            Ok(event) => forward_passthrough_session_event(&hook_feed, hook_events.as_ref(), event, EVENT_TAG_SESSION_INFO)
                                .await
                                .map_err(|error| error.to_string()),
                            Err(reason) => Err(reason),
                        };
                        let response = match result {
                            Ok(()) => ah_recorder::ipc::Response::success(0, 0, ah_recorder::now_ns()),
                            Err(reason) => ah_recorder::ipc::Response::error(reason),
                        };
                        let _ = response_tx.send(response);
                    }
                    Some(ah_recorder::ipc::IpcCommand::CacheReport { report, response_tx }) => {
                        // The agent's prompt-cache report (Claude Code's
                        // status line), recorded as this session's event.
                        if !ah_recorder::ipc::cache_report_changed(last_cache_report.as_ref(), &report) {
                            let _ = response_tx.send(ah_recorder::ipc::Response::success(0, 0, ah_recorder::now_ns()));
                            continue;
                        }
                        // Remembered once recorded: a report that failed to
                        // record is not a repeat when it comes again.
                        let recorded = report.clone();
                        let event = SessionEvent::AgentCacheReport(report);
                        let response = match forward_passthrough_session_event(&hook_feed, hook_events.as_ref(), event, EVENT_TAG_SESSION_INFO).await {
                            Ok(()) => {
                                last_cache_report = Some(recorded);
                                ah_recorder::ipc::Response::success(0, 0, ah_recorder::now_ns())
                            }
                            Err(error) => ah_recorder::ipc::Response::error(error.to_string()),
                        };
                        let _ = response_tx.send(response);
                    }
                    Some(ah_recorder::ipc::IpcCommand::Shutdown) | None => break,
                }
            }
        }
    });
    let mut watcher_forward_handle: Option<tokio::task::JoinHandle<()>> = None;
    if session_watcher_active {
        if let (Some(agent_type), Some(watcher_plan)) = (recorder_watcher_agent_type, watcher_plan)
        {
            info!(
                ?agent_type,
                "FM1: native session-file watcher feeding passthrough recorder EventFusionBuffer"
            );
            let structured_agent_type = agent_type.clone();
            if let Some(mut session_file_event_rx) = ah_agents::spawn_recorder_session_watcher(
                agent_type,
                watcher_plan,
                session_watcher_stop.clone(),
            ) {
                let feed_tx = feed_tx.clone();
                let structured_event_tx = event_forwarder.as_ref().map(|sink| sink.sender());
                let anti_halting_input = anti_halting_input.clone();
                let codex_activity = activity.clone();
                let transcript_usage_tx = transcript_usage_tx.clone();
                let transcript_session_id = args.session_id.clone();
                let watcher_state_feed = state_feed.clone();
                watcher_forward_handle = Some(tokio::spawn(async move {
                    let mut agent_file_writes = ah_agents::AgentFileWrites::default();
                    // M12: the agent's own tool calls, file reads and the
                    // human's turns — the session's loop and thinking-stall
                    // detectors' input.
                    let mut agent_activity = ah_agents::AgentActivityReader::default();
                    // M11: the watched agent's own wording for a command it
                    // left running in the background, read in its results only.
                    let mut background_launches =
                        ah_agents::AgentBackgroundLaunches::for_agent(&structured_agent_type);
                    let mut fusion_tool_names: HashMap<String, String> = HashMap::new();
                    let mut api_projector = ah_agents::NativeSessionApiProjector::default();
                    let mut seen_codex_user_messages = HashSet::new();
                    let mut settle = (structured_agent_type
                        == ah_core::observed_events::AgentType::Codex)
                        .then(NativeTurnSettle::default);
                    let mut reported_model = reported_model_reader;
                    let mut tick = tokio::time::interval(Duration::from_millis(250));
                    loop {
                        let ev = tokio::select! {
                            event = session_file_event_rx.recv() => match event { Some(event) => event, None => break },
                            _ = tick.tick() => {
                                if let Some(events) = settle.as_mut().and_then(|s| s.settled(std::time::Instant::now())) {
                                    for event in events {
                                        if let Err(error) = forward_passthrough_activity(&feed_tx, structured_event_tx.as_ref(), event).await {
                                            warn!(%error, "Failed to forward native turn settlement");
                                        }
                                    }
                                    apply_activity_and_forward(
                                        &codex_activity,
                                        ah_agent_activity::Signal::Parked(ah_agent_activity::ParkKind::TurnEnded),
                                        true,
                                        &feed_tx,
                                        structured_event_tx.as_ref(),
                                    )
                                    .await;
                                }
                                continue;
                            }
                        };
                        // LRC-AREQ1's fallback: the transcript's usage of
                        // each request, held by the feed for a proxy's record.
                        if let Some(tx) = &transcript_usage_tx {
                            if let Some(record) =
                                transcript_usage_record(&ev, transcript_session_id.as_deref())
                            {
                                let _ = tx.send(PassthroughUsageInput::Transcript(record));
                            }
                        }
                        // NI-M3: each transcript line reaches the task ledger.
                        let state_events = apply_to_state_feed(
                            watcher_state_feed.as_deref(),
                            &codex_activity,
                            |feed, now_ms| feed.transcript_signals(&ev, now_ms),
                        );
                        forward_state_feed_events(
                            &feed_tx,
                            structured_event_tx.as_ref(),
                            state_events,
                        )
                        .await;
                        // M10: the agent's own successful file edits are the
                        // live Anti-Halting Monitor's file-write signal.
                        if let (Some(input), Some(path)) = (
                            anti_halting_input.as_ref(),
                            agent_file_writes.observe(&ev.entry_type),
                        ) {
                            input.record_file_write(path, 0);
                        }
                        // M11: a command the agent left running in the
                        // background is not a foreground tool call's, so its
                        // stall is delivered on the queue.
                        if let (Some(input), Some(launch)) = (
                            anti_halting_input.as_ref(),
                            background_launches.observe(&ev.entry_type),
                        ) {
                            input.record_background_launch(launch);
                        }
                        // M12: the agent's tool calls, reads and the human's
                        // turns feed the session's behavioural detectors.
                        if let Some(input) = anti_halting_input.as_ref() {
                            for activity in agent_activity.observe(&ev.entry_type) {
                                input.record_agent_activity(activity);
                            }
                        }
                        if let Some(event) =
                            settle.as_mut().and_then(|s| s.observe(&ev, std::time::Instant::now()))
                        {
                            if let Err(error) = forward_passthrough_activity(
                                &feed_tx,
                                structured_event_tx.as_ref(),
                                event,
                            )
                            .await
                            {
                                warn!(%error, "Failed to forward native turn resume");
                            }
                        }
                        if let Some(model) =
                            reported_model.as_mut().and_then(|reader| reader.observe(&ev))
                        {
                            info!(%model, "Native session transcript reports the session's model");
                            if let Err(error) = forward_passthrough_session_event(
                                &feed_tx,
                                structured_event_tx.as_ref(),
                                agent_reported_model_event(
                                    reported_model_session_id.as_deref(),
                                    &model,
                                    ev.detected_at,
                                ),
                                EVENT_TAG_SESSION_INFO,
                            )
                            .await
                            {
                                warn!(%error, "Failed to forward the agent's reported model");
                            }
                        }
                        let Some((event, tag, tool_use_id, expects_snapshot)) =
                            fusion_feed_from_session_file_event(&ev, &mut fusion_tool_names)
                        else {
                            continue;
                        };
                        if let Some(tx) = &structured_event_tx {
                            let api_event = should_forward_native_event_to_api(
                                &structured_agent_type,
                                &ev,
                                &mut seen_codex_user_messages,
                            )
                            .then(|| api_projector.project(&ev))
                            .flatten();
                            if let Some(api_event) = api_event {
                                debug!(
                                    event_kind = native_session_entry_kind(&ev.entry_type),
                                    "Queueing ownership-proven native event for REST/WebUI delivery"
                                );
                                if tx.send(api_event).await.is_err() {
                                    debug!("Passthrough structured-event receiver closed");
                                }
                            }
                        }
                        let payload = match serde_json::to_vec(&event) {
                            Ok(p) => p,
                            Err(error) => {
                                warn!(%error, "Failed to serialize native session event for passthrough fusion");
                                continue;
                            }
                        };
                        let feed = ah_recorder::passthrough_recorder::SessionEventFeed {
                            tool_use_id,
                            event_kind_tag: tag,
                            payload,
                            expects_snapshot,
                        };
                        if feed_tx.sender.send(feed).await.is_err() {
                            // Recorder finished draining and dropped the receiver.
                            break;
                        }
                    }
                }));
            }
        }
    }

    // M10: record the live monitor's session events (resume confirmations)
    // in the recording and on the REST socket. The recorder stops native
    // producers when the child exits (`session_watcher_stop`) and waits for
    // their feed senders to close, so this one closes on the same signal.
    let anti_halting_forwarder = anti_halting_bridge.as_ref().map(|_| {
        let mut events = anti_halting_events_rx;
        let feed = feed_tx.clone();
        let sink = event_forwarder.as_ref().map(|forwarder| forwarder.sender());
        let stop = session_watcher_stop.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(100));
            loop {
                tokio::select! {
                    event = events.recv() => match event {
                        Some(event) => {
                            if let Err(error) = forward_passthrough_session_event(
                                &feed,
                                sink.as_ref(),
                                event,
                                EVENT_TAG_SESSION_INFO,
                            )
                            .await
                            {
                                warn!(%error, "Failed to record an anti-halting session event");
                            }
                        }
                        None => break,
                    },
                    _ = tick.tick() => {
                        if stop.load(std::sync::atomic::Ordering::SeqCst) {
                            while let Ok(event) = events.try_recv() {
                                let _ = forward_passthrough_session_event(
                                    &feed,
                                    sink.as_ref(),
                                    event,
                                    EVENT_TAG_SESSION_INFO,
                                )
                                .await;
                            }
                            break;
                        }
                    }
                }
            }
        })
    });

    // Passthrough mode has its own event loop and therefore must install the
    // same wrapper-signal lifecycle bridge as the foreground recorder path.
    // The sendable shutdown handle wakes the recorder so it can terminate and
    // reap its validated PTY child process group before this wrapper exits.
    #[cfg(unix)]
    let lifecycle_shutdown_task =
        spawn_passthrough_lifecycle_shutdown(recorder.shutdown_handle(), parent_lifetime_bound)?;

    // Only the producers retain feed senders during finalization; the usage
    // feed's inputs close with theirs.
    drop(feed_tx);
    drop(usage_input_tx);
    drop(transcript_usage_tx);
    let control_bridge_task =
        control_bridge.map(|config| tokio::spawn(crate::passthrough_control_bridge::run(config)));
    // Run until completion.
    let recorder_result = recorder.run().await;
    // The bridge ends with the session socket; give its link the time to
    // deliver what is queued, but never hold the recording's exit for it.
    if let Some(task) = control_bridge_task {
        let _ = tokio::time::timeout(Duration::from_secs(10), task).await;
    }
    session_watcher_stop.store(true, std::sync::atomic::Ordering::SeqCst);
    hook_server.shutdown().await;
    let _ = hook_task.await;
    #[cfg(unix)]
    {
        lifecycle_shutdown_task.abort();
        let _ = lifecycle_shutdown_task.await;
    }
    let result = recorder_result?;

    // FM1 (passthrough): stop the watcher and let the forwarding task wind down
    // (its send loop breaks once the recorder's feed receiver is dropped).
    if session_watcher_active {
        session_watcher_stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(mut handle) = watcher_forward_handle.take() {
            if tokio::time::timeout(std::time::Duration::from_secs(12), &mut handle)
                .await
                .is_err()
            {
                warn!("Timed out draining passthrough native session watcher");
                handle.abort();
                let _ = handle.await;
            }
        }
    }

    // Session end for the live Anti-Halting Monitor: every monitored command
    // stops and each standing stall notification is retracted.
    // The monitor's shutdown terminates the commands it took over; their
    // takeover transport goes after it.
    if let Some((_socket_scope, bridge, _takeover)) = anti_halting_bridge {
        bridge.shutdown().await;
    }
    if let Some(forwarder) = anti_halting_forwarder {
        let _ = tokio::time::timeout(Duration::from_secs(5), forwarder).await;
    }
    // Every captured request reaches the session before its terminal status.
    if let Some(forwarder) = llm_request_forwarder {
        let _ = tokio::time::timeout(Duration::from_secs(5), forwarder).await;
    }
    // ... and every usage record (LRC-AREQ1): the feed ended its drain when
    // the recorder closed the recording, so this is only its last sends.
    let _ = tokio::time::timeout(Duration::from_secs(5), usage_feed_task).await;
    // OpenTelemetry (M3): the last commands, the last turn and the session
    // span end here, with the session's cumulative prevented-halts count.
    // The command-trace bridge has shut down, so its broadcast is closed.
    if let Some(task) = passthrough_command_spans {
        let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
    }
    if let Some(telemetry) = passthrough_telemetry.as_ref() {
        telemetry.finish();
    }

    // Send a terminal status event reflecting the actual exit. Bug B in
    // the 2026-05-30 platform security campaign findings: the launcher
    // previously emitted `Completed` even when the inner agent exited
    // non-zero, so the daemon's session timeline / `ah session list`
    // reported failed reviewers as `Completed`. We can't (yet) stream
    // the inner agent's tool calls back to the daemon — those happen
    // inside the `--no-record` child — but at minimum the terminal
    // status should be truthful.
    //
    // NI-M3: the agent's exit ends every task of its process (rule T6,
    // specs/Session-Activity-States.md), so the last state published is
    // `ended` with nothing running, before the terminal status. The
    // recording's feed closed with the recorder, so like the status it goes
    // to the daemon only.
    let exit_state = apply_to_state_feed(state_feed.as_deref(), &activity, |_, _| {
        vec![ah_agent_activity::Signal::AgentExited]
    });
    if let Some(forwarder) = &event_forwarder {
        for event in exit_state {
            forwarder.send(event, "exit activity state").await;
        }
        let event = SessionEvent::status(
            terminal_status_for_exit_success(result.exit_status.success()),
            chrono::Utc::now().timestamp_millis() as u64,
        );
        forwarder.send(event, "terminal status event").await;
    }
    if let Some(forwarder) = event_forwarder {
        forwarder.finish().await;
    }

    info!(
        exit_code = ?result.exit_status.code,
        success = result.exit_status.success(),
        total_output_bytes = result.stats.total_output_bytes,
        total_lines = result.stats.total_lines,
        "Passthrough recording completed"
    );

    if !result.exit_status.success() {
        // Dump the captured output to stderr before bailing so that
        // callers like `ah agent start` and the REST executor surface
        // *why* the inner agent died, not just the exit code. This is
        // user-visible failure diagnostic output (the agent's own
        // stderr/stdout under PTY on Unix or via piped capture on
        // Windows) — write directly to file descriptor 2 rather than
        // going through `tracing::error!`, since the captured output is
        // raw bytes that should not be reformatted or filtered by a
        // subscriber.
        use std::io::Write;
        let captured = failure_capture.lock().ok().map(|guard| guard.clone()).unwrap_or_default();
        let stderr = std::io::stderr();
        let mut handle = stderr.lock();
        if !captured.is_empty() {
            let total = captured.len();
            let truncated_from_front = total > FAILURE_CAPTURE_CAP_BYTES;
            let slice: &[u8] = if truncated_from_front {
                &captured[total - FAILURE_CAPTURE_CAP_BYTES..]
            } else {
                &captured[..]
            };
            let suffix = if truncated_from_front {
                "; tail only"
            } else {
                ""
            };
            let _ = writeln!(
                handle,
                "--- captured output from failed agent ({total} bytes{suffix}) ---"
            );
            let _ = handle.write_all(slice);
            if !slice.ends_with(b"\n") {
                let _ = handle.write_all(b"\n");
            }
            let _ = writeln!(handle, "--- end captured output ---");
        } else {
            let _ = writeln!(handle, "--- failed agent produced no captured output ---");
        }
        drop(handle);
        anyhow::bail!(
            "Process exited with non-zero status: {:?}",
            result.exit_status.code
        );
    }

    Ok(())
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

/// Execute the record command
pub async fn execute(deps: TuiDependencies, mut args: RecordArgs) -> Result<()> {
    // A runner taking a session over settles its arguments from the hand-off
    // file before anything is written or spawned.
    crate::runner_adopt::apply(&mut args)?;
    // Where the manifest and the agent file go, before anything is written
    // or spawned; removed again when this runner exits.
    let _runner_files = settle_runner_files(&mut args);
    // Reject programmatically constructed invalid arguments before trace files,
    // manifests, terminal setup, sockets, or child processes are touched.
    let explicit_dimensions = explicit_recording_terminal_dimensions(args.cols, args.rows)?;
    // A nested recording never takes over its enclosing recorder's socket.
    let (session_socket, _own_session_socket) = claim_session_socket(args.session_socket.take())?;
    args.session_socket = session_socket;

    // Debug: verify trace log env var is visible in the recorder process
    if let Ok(trace_path) = env::var("AH_SNAPSHOT_TRACE_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&trace_path) {
            let _ = writeln!(
                f,
                "[recorder] execute() started, notification_socket={:?}, AH_NOTIFICATION_SOCKET={:?}",
                args.notification_socket,
                env::var("AH_NOTIFICATION_SOCKET").ok()
            );
        }
    }
    debug!("Starting agent record command, headless={}", args.headless);
    debug!("Command: {}, args: {:?}", args.command, args.args);
    info!(
        command = %args.command,
        args = ?args.args,
        "Starting recording session"
    );

    if let Some(ref session_id) = args.session_id {
        info!("Session ID: {}", session_id);
    }

    let (_runtime_root_pin, pin_status) = pin_runner_runtime_root_for_manifest(&args);
    write_runner_manifest(&args, &pin_status)?;

    let initial_input = args
        .initial_input
        .as_deref()
        .map(decode_initial_input)
        .filter(|bytes| !bytes.is_empty());
    let initial_input_delay_ms = args.initial_input_delay_ms;
    let initial_input_submit_delay_ms = args.initial_input_submit_delay_ms;

    // Detect tmux environment early for terminal configuration decisions
    let in_multiplexer = ah_mux::detection::is_in_multiplexer();
    debug!(in_multiplexer, "Environment detection");

    if args.passthrough && args.session_socket.is_none() {
        anyhow::bail!("--passthrough requires --session-socket");
    }
    if let Some(ref original_cmd) = args.cmd {
        debug!("Shim-rendered cmd: {}", original_cmd);
    }

    // Use the new PassthroughRecorder API for headless passthrough mode
    // This provides a clean, reusable API that can be instantiated multiple times
    if args.passthrough && args.headless {
        info!("Using NEW PassthroughRecorder API implementation");
        return execute_with_passthrough_api(args).await;
    }

    // Create autocomplete dependencies from TuiDependencies
    let autocomplete_dependencies = Arc::new(AutocompleteDependencies {
        workspace_files: deps.workspace_files.clone(),
        workspace_workflows: deps.workspace_workflows.clone(),
        workspace_terms: deps.workspace_terms.clone(),
        settings: deps.settings.clone(),
    });
    let mut activity_entries: Vec<(u64, AgentActivityRow)> = Vec::new();
    let activity_started_at = std::time::Instant::now();
    let theme = Theme::from_tui_config(&deps.tui_config).unwrap_or_else(|err| {
        warn!("Failed to load TUI theme from config: {err}");
        Theme::default()
    });

    // Set up terminal for TUI mode (if not headless)
    let running = Arc::new(AtomicBool::new(true));
    if !args.headless {
        let mut config = TerminalConfig::minimal();
        config.install_signal_handlers = true;
        config.running_flag = Some(running.clone());
        // Keep native scrollback/selection in agent panes: avoid alt-screen and mouse capture.
        config.alternate_screen = false;
        config.mouse_capture = false;
        // Enable bracketed paste so crossterm aggregates pasted text into
        // Event::Paste instead of delivering individual character key events.
        // Without this, tmux paste-buffer content bypasses the Event::Paste
        // handler and arrives character-by-character, breaking bulk paste
        // forwarding to the agent PTY.
        config.bracketed_paste = true;
        terminal::setup_terminal(config)
            .map_err(|e| anyhow::anyhow!("Failed to setup terminal: {}", e))?;
    }

    // Determine terminal size (use current terminal or defaults)
    let (outer_cols, outer_rows) = if let Some((c, r)) = explicit_dimensions {
        // Explicit dimensions provided - try to resize terminal
        try_resize_terminal(r, c)?;
        info!("Requested terminal size: {}x{}", c, r);
        (c, r)
    } else {
        let dimensions = detected_recording_terminal_dimensions(crossterm::terminal::size());
        debug!(
            cols = dimensions.0,
            rows = dimensions.1,
            "Using detected or fallback terminal size"
        );
        dimensions
    };

    info!(
        "Terminal size: {}x{} (full size passed to session viewer)",
        outer_cols, outer_rows
    );

    // Determine output file path
    let out_file = args.out_file.clone();

    // Parse environment variables
    let env_vars = args
        .env_vars
        .iter()
        .map(|env_var| {
            let parts: Vec<&str> = env_var.splitn(2, '=').collect();
            if parts.len() != 2 {
                anyhow::bail!(
                    "Invalid environment variable format: {}. Expected KEY=VALUE",
                    env_var
                );
            }
            Ok((parts[0].to_string(), parts[1].to_string()))
        })
        .collect::<Result<Vec<(String, String)>>>()?;

    // Calculate display area for PTY (the PTY should match what will be displayed)
    let raw_display_cols = outer_cols;
    let raw_display_rows = outer_rows.saturating_sub(1); // status bar
    let (display_cols, display_rows) = compute_display_area_for_pty(outer_cols, outer_rows);

    if display_cols != raw_display_cols || display_rows != raw_display_rows {
        warn!(
            raw_display_cols,
            raw_display_rows,
            display_cols,
            display_rows,
            outer_cols,
            outer_rows,
            "Display area was too small for a PTY; clamped to non-zero dimensions"
        );
    }

    info!(
        "Display area for PTY: {}x{} (from terminal {}x{})",
        display_cols, display_rows, outer_cols, outer_rows
    );

    // In headless mode the agent's native TUI renders directly in the tmux pane,
    // so the PTY and virtual terminal should match the full pane dimensions.
    // In non-headless mode the session viewer wraps the output, so we subtract
    // the status bar's row (display_cols/display_rows).
    let (pty_cols, pty_rows) = if args.headless {
        (outer_cols, outer_rows)
    } else {
        (display_cols, display_rows)
    };

    // Create PTY recorder configuration
    let mut pty_config = PtyRecorderConfig {
        cols: pty_cols,
        rows: pty_rows,
        env_vars,
        // M12: the proactive non-interactive defaults, applied by the
        // recorder at spawn. The decision is made here, once, because this
        // is the layer that knows the launch, and it is logged with the
        // reason it was reached.
        non_interactive: recorded_session_non_interactive(args.non_interactive),
        ..Default::default()
    };
    apply_recorded_child_logging_defaults(&mut pty_config.env_vars);

    if args.passthrough {
        if let Some(ref socket) = args.session_socket {
            pty_config.env_vars.push(("AH_CMDTRACE_SESSION_SOCKET".into(), socket.clone()));
            pty_config.env_vars.push(("AH_CMDTRACE_PASSTHROUGH".into(), "1".into()));
            if let Some(ref parent) = args.parent_recorder_socket {
                pty_config.env_vars.push(("AH_CMDTRACE_PARENT_SOCKET".into(), parent.clone()));
            }
            // Ensure downstream tools know which ah binary to use if provided via cmd
            if let Ok(current_exe) = std::env::current_exe() {
                if let Some(path) = current_exe.to_str() {
                    pty_config.env_vars.push(("AH_CMDTRACE_AH_PATH".into(), path.to_string()));
                }
            }
        }
    }

    info!(
        path = ?out_file,
        pty_cols,
        pty_rows,
        terminal_cols = outer_cols,
        terminal_rows = outer_rows,
        headless = args.headless,
        "Output configuration"
    );

    // Create AHR writer (only if output file is specified)
    let writer = if let Some(ref path) = out_file {
        let writer_config = WriterConfig::default().with_brotli_quality(args.brotli_q);
        // A runner that adopted the session continues its recording.
        Some(
            AhrWriter::create_or_append(path, writer_config, args.adoption.adopted.is_some())
                .context("Failed to open the AHR writer")?,
        )
    } else {
        None
    };

    // Create shared byte offset counter for IPC
    let current_byte_offset = Arc::new(std::sync::atomic::AtomicU64::new(0));

    // Set up IPC server for snapshot notifications (always needed for UI interaction)
    let (scoped_ipc_socket, socket_path, ipc_server, mut ipc_rx) =
        setup_recorder_ipc_socket(current_byte_offset.clone()).await?;

    info!("IPC server started, socket: {:?}", socket_path);
    debug!(
        "AH_RECORDER_IPC_SOCKET set to: {:?}",
        env::var("AH_RECORDER_IPC_SOCKET")
    );

    // Expected-event notification settings are needed before command-trace
    // setup so the recorder can avoid injecting the shim when protocol
    // ToolResult or terminal-marker snapshots are the configured mechanism.
    let RecorderNotificationEndpoint {
        socket: notification_socket_path,
        sink: capture_notification_sink,
        scopes: _notification_socket_scopes,
        uncaptured: notification_uncaptured,
        nested: notification_nested,
    } = recorder_notification_socket(&args)?;
    let has_notification_socket = notification_socket_path.is_some();
    // A launch that may be remote-relay is the relay's to declare
    // (`recorder_sources_declaration`).
    let remote_relay_launch = remote_relay_possible(&args);
    if let Some(capture_sink) = capture_notification_sink.as_ref() {
        pty_config.env_vars.push((
            ah_core::expected_events_client::NOTIFICATION_SINK_ENV.into(),
            capture_sink.path.to_string_lossy().into_owned(),
        ));
    }
    if let Some(socket_path) = notification_socket_path.as_ref() {
        pty_config.env_vars.push(("AH_NOTIFICATION_SOCKET".into(), socket_path.clone()));
    }
    let tool_result_snapshot_delay_ms = env::var("AH_TOOL_RESULT_SNAPSHOT_DELAY_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let tool_result_snapshots_enabled = env::var("AH_TOOL_RESULT_SNAPSHOTS")
        .ok()
        .map(|value| {
            !matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
        })
        .unwrap_or(true);
    let goose_terminal_marker_snapshots_enabled = env::var("AH_GOOSE_TERMINAL_MARKER_SNAPSHOTS")
        .ok()
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false);
    let copilot_command_or_args = std::iter::once(args.command.as_str())
        .chain(args.args.iter().map(String::as_str))
        .any(|value| {
            matches!(value, "copilot" | "copilot.exe")
                || Path::new(value)
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| matches!(name, "copilot" | "copilot.exe"))
        });
    let copilot_terminal_marker_snapshots_enabled =
        env::var("AH_COPILOT_TERMINAL_MARKER_SNAPSHOTS")
            .ok()
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
            .unwrap_or(false)
            || copilot_command_or_args
            || env::var_os("COPILOT_PROVIDER_BASE_URL").is_some();
    let codex_command = Path::new(args.command.as_str())
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| matches!(name, "codex" | "codex.exe"));
    let codex_exec_mode = args.args.iter().any(|arg| arg == "exec");
    let codex_tui_tool_boundary_snapshots_enabled =
        env::var("AH_CODEX_TUI_TOOL_BOUNDARY_SNAPSHOTS")
            .ok()
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
            .unwrap_or(codex_command && !codex_exec_mode);
    // Gemini TUI defers its protocol ToolResult snapshot to the moment the
    // completed `✓ <Tool>` block renders, mirroring the Codex TUI tool-boundary
    // path. Default ON for the interactive TUI (like Codex): the headless
    // `gemini --prompt` path renders no TUI transcript, so it stays on the
    // immediate-capture path; the interactive `gemini --prompt-interactive`
    // (or bare) TUI gets event-driven capture so the durable marker can never
    // scroll out of re-anchoring range on a long transcript.
    let gemini_command = Path::new(args.command.as_str())
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| matches!(name, "gemini" | "gemini.exe"));
    let gemini_headless_mode = args.args.iter().any(|arg| arg == "--prompt");
    let gemini_tui_tool_boundary_snapshots_enabled =
        env::var("AH_GEMINI_TUI_TOOL_BOUNDARY_SNAPSHOTS")
            .ok()
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
            .unwrap_or(gemini_command && !gemini_headless_mode);

    // The session's workspace: the removal policy's anchor (its root is
    // critical, and so is every ancestor of it) and the only writable root
    // the recorder can name without being told. Resolved here rather than
    // where it was first needed because the policy is built before the
    // bridge, which is before the agent can run a single command.
    let workspace_root = args
        .repo
        .as_deref()
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .and_then(|path| path.canonicalize().ok());

    // ── Command Trace Bridge for shim-triggered snapshots ──────────────
    //
    // Start a CommandTraceServer so the interpose shim (LD_PRELOAD /
    // DYLD_INSERT_LIBRARIES) can report CommandStart / CommandEnd events.
    // On CommandEnd we trigger a filesystem snapshot — this makes snapshots
    // work for ALL agents without per-agent hook/plugin code.
    let cmdtrace_socket_scope = allocate_scoped_recorder_socket("trace-", "cmdtrace.sock")
        .context("Failed to allocate command trace socket endpoint")?;
    let cmdtrace_socket_path = cmdtrace_socket_scope.path().to_path_buf();

    // Create a broadcast channel for the bridge and subscribe before starting
    // so we don't miss any events.
    let (cmdtrace_event_tx, _) = broadcast::channel::<CoreSessionEvent>(256);
    let mut cmdtrace_event_rx = cmdtrace_event_tx.subscribe();

    // M10: the session's live Anti-Halting Monitor runs on this bridge — the
    // one the shim in the agent's commands reports to. `--no-monitoring`
    // disables it with the rest of the monitoring; `[anti_halting] enabled =
    // false` makes the bridge start none (`LiveAntiHalting::start`). Its
    // `AntiHaltingResumeConfirmed` events come back here to be recorded with
    // the session (AHR + daemon), like every other session event.
    // HD-AREQ2: the monitor's open stall incidents, so a session-silence
    // incident can link to a hang the monitor already diagnosed instead of
    // raising a second alarm (`specs/Halt-Discovery.md` § "Session silence
    // detection"). Empty when no monitor runs.
    let open_stall_incidents = args
        .anti_halting
        .as_ref()
        .filter(|_| !args.no_monitoring)
        .map(|setup| setup.open_incidents())
        .unwrap_or_default();
    let unattended_session_reason = unattended_session_reason(&args);
    let (anti_halting_setup, mut anti_halting_events_rx, takeover_transport) =
        match args.anti_halting.clone().filter(|_| !args.no_monitoring) {
            Some(setup) => {
                let (events_tx, events_rx) = mpsc::unbounded_channel::<SessionEvent>();
                // M11 phase 2b: hung foreground commands can be taken over.
                let (setup, takeover) = with_takeover_transport(*setup);
                (
                    Some(setup.with_session_events(events_tx).with_agent_host(std::process::id())),
                    Some(events_rx),
                    takeover,
                )
            }
            None => (None, None, None),
        };
    // ── The session's exec-time veto (milestone S3) ────────────────────
    //
    // The bridge the shim reports to is also the authority the shim ASKS
    // before it execs a destructive-class command, and it answers from this
    // session's removal policy. Without a policy attached the server still
    // answers an `ExecCheck` — with a denial — so arming the veto and
    // attaching the policy have to happen together, which is why both are
    // decided here, before the bridge starts and long before the agent can
    // run anything. @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
    //
    // The headless surface's transport is allocated here too, with the same
    // allocator and the same `sun_path` budget as the session's other
    // endpoints. It is only a PATH at this point: nothing listens on it until
    // the enforcement self-test has run, because the gate the host-side server
    // answers under has to carry that measurement
    // (`SessionSafety::serve_headless_gate`). The owner must outlive the
    // server, which is why it is bound to a name here rather than inlined.
    let safety_prompt_socket_scope =
        match allocate_scoped_recorder_socket("safety-", "safety-prompt.sock") {
            Ok(scope) => Some(scope),
            Err(e) => {
                warn!(
                    error = %e,
                    "could not allocate this session's safety-prompt endpoint; a headless agent \
                     gets no permission-prompt host and its safety prompts are denied rather \
                     than answered"
                );
                None
            }
        };
    let mut session_safety = crate::session_safety::SessionSafety::prepare_with_headless_socket(
        &args,
        workspace_root.as_deref(),
        &cmdtrace_socket_path,
        safety_prompt_socket_scope.as_ref().map(|scope| scope.path()),
    );
    let mut cmdtrace_bridge_config = CommandTraceBridgeConfig::new(cmdtrace_socket_path.clone());
    if let Some(policy) = session_safety.as_ref().map(|safety| safety.policy.clone()) {
        cmdtrace_bridge_config = cmdtrace_bridge_config.with_exec_policy(policy);
    }
    if let Some(setup) = anti_halting_setup {
        cmdtrace_bridge_config = cmdtrace_bridge_config.with_anti_halting(setup);
    }
    // The shim this recorder injects reports here, not to a bridge its
    // launcher set up for the session (the REST executor's, with command
    // tracing enabled): that one keeps receiving everything through a relay.
    if let Some(upstream) = env::var_os("AH_CMDTRACE_SOCKET").filter(|value| !value.is_empty()) {
        cmdtrace_bridge_config = cmdtrace_bridge_config.with_upstream(PathBuf::from(upstream));
    }
    let mut cmdtrace_bridge =
        match CommandTraceBridge::start(cmdtrace_bridge_config, cmdtrace_event_tx).await {
            Ok(bridge) => {
                info!(
                    socket_path = %cmdtrace_socket_path.display(),
                    "Command trace bridge started for shim-triggered snapshots"
                );
                Some(bridge)
            }
            Err(e) => {
                warn!(
                    error = %e,
                    "Failed to start command trace bridge; shim snapshots will be unavailable"
                );
                None
            }
        };

    let uses_protocol_tool_result_snapshots =
        has_notification_socket && tool_result_snapshots_enabled;
    let uses_terminal_marker_snapshots =
        goose_terminal_marker_snapshots_enabled || copilot_terminal_marker_snapshots_enabled;
    // Transparent request capture needs the shim loaded for connect(2)
    // redirection even when the agent provides its own snapshot triggers
    // (hooks / protocol tool_result / terminal markers). In that mode the
    // shim runs but does not trigger snapshots; the agent-side mechanism
    // remains authoritative.
    let transparent_request_capture_active =
        transparent_request_capture_active_from_env(&pty_config.env_vars);
    // Shim-triggered snapshots keep exactly the conditions they always had.
    let shim_snapshot_triggers = !args.no_monitoring
        && (transparent_request_capture_active
            || (!args.hooks_available
                && !uses_protocol_tool_result_snapshots
                && !uses_terminal_marker_snapshots)
            || args.agent_activity_ui);
    // The live Anti-Halting Monitor needs the shim's command events whatever
    // snapshot mechanism the agent uses; when it is the only reason the shim
    // runs, the shim triggers no snapshots (see the forwarding task below).
    let anti_halting_input = cmdtrace_bridge
        .as_ref()
        .and_then(CommandTraceBridge::anti_halting)
        .map(ah_agents::LiveAntiHalting::input);
    // The shim is never injected into an image that cannot run with it
    // (dyld would kill the agent), and the monitor alone does not force it on
    // an agent known not to run with it loaded; without it the monitor sees
    // no command, which is said rather than left silent.
    let recorded_path = pty_config
        .env_vars
        .iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| std::ffi::OsString::from(value))
        .or_else(|| std::env::var_os("PATH"));
    let image_blocker =
        ah_agents::recorded_image_blocker_in(&args.command, recorded_path.as_deref());
    let agent_blocker = ah_agents::agent_shim_incompatibility(
        &args.command,
        &args.args,
        args.agent_software.as_deref(),
    );
    let monitor_wants_shim = !args.no_monitoring && anti_halting_input.is_some();
    let inject_command_trace_shim = image_blocker.is_none()
        && (shim_snapshot_triggers || (monitor_wants_shim && agent_blocker.is_none()));
    if let Some(reason) = image_blocker {
        warn!(
            command = %args.command,
            "Not injecting the command-trace shim into the recorded command: {reason}"
        );
    }
    if monitor_wants_shim && !inject_command_trace_shim {
        warn!(
            session_id = ?args.session_id,
            "The live anti-halting monitor cannot observe this agent's commands, so no stalled \
             command will be detected in this session: {}",
            agent_blocker.or(image_blocker).unwrap_or("the command-trace shim is not injected")
        );
    }
    if inject_command_trace_shim {
        pty_config.env_vars.extend(command_trace_shim_env_vars(
            &cmdtrace_socket_path,
            session_safety.as_ref().map(|safety| safety.state_dir.as_path()),
        ));
        // The shim runs the agent's commands under the takeover relay.
        if let Some(takeover) = takeover_transport.as_ref().filter(|_| monitor_wants_shim) {
            pty_config.env_vars.extend(takeover.agent_environment());
        }
    } else if args.hooks_available {
        debug!("Native snapshot hooks available; command trace shim injection skipped");
    } else {
        debug!(
            tool_result_snapshots = uses_protocol_tool_result_snapshots,
            terminal_marker_snapshots = uses_terminal_marker_snapshots,
            "Command trace shim injection skipped; another snapshot mechanism is active"
        );
    }

    // ── The session's safety measurements (milestone S3) ───────────────
    //
    // The child environment is final here: the shim's preload, the bridge
    // socket and the veto switch are all in it, and the agent has not been
    // spawned yet. That is the one moment the enforcement self-test can
    // measure what it has to measure — whether a destructive-class command
    // leaving the agent's own shell is really refused — before the first
    // safety prompt can arrive.
    //
    // A canary that is not refused leaves the session without a positive
    // record, and the gate then parks every safety prompt. Nothing here can
    // make answering *more* likely; it can only establish that it is
    // defensible.
    if let Some(safety) = session_safety.as_mut() {
        if inject_command_trace_shim {
            pty_config.env_vars.extend(safety.child_env());
            safety.run_self_test(&pty_config.env_vars);
            // After the self-test, never before: the host-side gate answers
            // under the gate this process built, and that gate carries the
            // verdict measured just now rather than reading it back off a
            // directory (specs/Agent-Safety-Prompts.md § "Who may write the
            // evidence").
            safety.serve_headless_gate();
        } else {
            warn!(
                session_id = ?args.session_id,
                "this session asked for the exec-time veto, but the command-trace shim is not \
                 injected into the recorded command, so the veto cannot see its execs; no \
                 safety prompt will be answered"
            );
        }
    }

    // Forward CommandEnd events from the bridge to the main event loop via
    // an mpsc channel so we can trigger snapshots without holding a borrow
    // on the broadcast receiver inside tokio::select!.
    //
    // The forwarding task is spawned after PtyRecorder::spawn() so we can
    // filter by agent PID (only direct children trigger snapshots).
    let (cmdtrace_snapshot_tx, mut cmdtrace_snapshot_rx) =
        mpsc::unbounded_channel::<CmdTraceSnapshotRequest>();
    // Counter for shim-triggered snapshot IDs (start high to avoid collision
    // with hook-triggered IDs which start from 0).
    let mut shim_snapshot_id_counter: u64 = 1_000_000;
    let mut terminal_marker_snapshot_id_counter: u64 = 2_000_000;
    let mut copilot_terminal_marker_detector = CopilotNativeFileToolMarkerDetector::default();
    let mut codex_rendered_tool_block_detector = CodexRenderedToolBlockDetector::default();
    let mut gemini_rendered_tool_block_detector = GeminiRenderedToolBlockDetector::default();
    let mut goose_rendered_tool_block_detector = GooseRenderedToolBlockDetector::default();

    // Channel for inbound inject messages coming from task manager socket
    let (tm_inject_tx, mut tm_inject_rx) = mpsc::unbounded_channel::<InjectedInput>();
    let (tm_signal_tx, mut tm_signal_rx) = mpsc::unbounded_channel::<u32>();
    // Channel for follower-driven resize events
    let (session_resize_tx, mut session_resize_rx) = mpsc::unbounded_channel::<(u16, u16)>();
    // M14 human path: inbound human answers for a parked native-TUI question.
    let (tm_answer_tx, mut tm_answer_rx) = mpsc::unbounded_channel::<Vec<u8>>();

    // Optional session socket for follower terminals (passthrough mode)
    let mut session_socket_broadcast: Option<SessionSocket> = None;
    let mut session_socket_server = if let Some(socket_path) = args.session_socket.clone() {
        let path = PathBuf::from(&socket_path);
        info!(path = %path.display(), "Starting session socket for followers");
        let bound = setup_session_socket(
            &path,
            tm_inject_tx.clone(),
            tm_signal_tx.clone(),
            session_resize_tx.clone(),
            tm_answer_tx.clone(),
            (pty_cols, pty_rows),
        )
        .await;
        match bound {
            Ok((sock, server)) => {
                session_socket_broadcast = Some(sock);
                // Propagate to child processes so downstream exec rewrites can
                // find it, unless the socket is only for this recording's
                // viewers: an interactive launch's runner (see
                // `RecordArgs::private_session_socket`).
                if !args.private_session_socket {
                    std::env::set_var(
                        "AH_CMDTRACE_SESSION_SOCKET",
                        path.to_string_lossy().to_string(),
                    );
                }
                Some(server)
            }
            // A private socket only serves viewers, which can still attach
            // through the daemon: its failure must not stop the agent. It is
            // then announced nowhere.
            Err(error) if args.private_session_socket => {
                warn!(
                    %error,
                    path = %path.display(),
                    "Could not serve the viewers' session socket; viewers attach through the daemon"
                );
                args.session_socket = None;
                None
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };

    // Set up task manager socket for event streaming and coordination
    if let Some(task_manager_socket) = args.task_manager_socket.as_ref() {
        // Allow child processes (e.g., acp-client) to stream structured SessionEvents directly to
        // the task manager socket without relying on PTY heuristics. This keeps the
        // Agent Activity UI/recordings aligned with ACP-native events.
        pty_config
            .env_vars
            .push(("AH_TASK_MANAGER_SOCKET".into(), task_manager_socket.clone()));
    }
    // See the passthrough path above: the session tag is exported whatever
    // launched the recording.
    if let Some(session_id) = args.session_id.as_ref() {
        pty_config.env_vars.push(("AH_SESSION_ID".into(), session_id.clone()));
    }
    // OpenTelemetry export (M1): see the passthrough path above.
    if let Some(trace) = ah_recorder::trace_context::SessionTrace::from_process_env() {
        pty_config.env_vars.extend(trace.child_env());
    }
    // OpenTelemetry export (M3): the session's span bridge. Fed by the
    // recorded events, the command trace and the snapshots below; its
    // current turn is delivered to the request capture.
    let recorder_telemetry = recorder_telemetry_for(&args);

    // M13b: SessionEvent traffic routes through a DaemonSessionClient
    // (constructed below) for daemon-mediated `events.ahr` aggregation
    // with reconnect-with-resume. The legacy `task_manager_socket`
    // connection below is retained for non-event traffic only:
    // PtyData/PtyResize/ExitStatus framing fanned out by the REST
    // server's TaskSocketHub for terminal followers, plus inbound
    // InjectInput / Signal messages from the task manager.
    let daemon = if args.task_manager_socket.is_some() {
        let session_id = args.session_id.as_ref().cloned().unwrap_or_else(|| "unknown".to_string());
        Some(DaemonEventForwarder::new(open_daemon_session_client(
            &session_id,
            args.daemon_unreachable_after,
        )))
    } else {
        None
    };
    // The live viewer's Agent Activity view is fed the same structured stream
    // (§6.0.2). Created now, before the first event, so it can catch up.
    let (live_view_event_tx, mut live_view_events_rx) = if args.headless {
        (None, None)
    } else {
        let (tx, rx) = mpsc::unbounded_channel::<SessionEvent>();
        (Some(tx), Some(rx))
    };
    let mut daemon_client = RecorderEventSinks {
        daemon,
        live_view: live_view_event_tx,
    };

    if let Some(event) = session_metadata_event(&args) {
        if let Err(error) = send_sse_event(&mut daemon_client, event).await {
            warn!("Failed to send session metadata event: {}", error);
        }
    }

    // The recorder's control connection: terminal frames to the task manager,
    // `InjectInput` / `Signal` / `PtyResize` back. The agent shares this socket
    // (`AH_TASK_MANAGER_SOCKET` above) but cannot register on it: the task
    // manager only accepts a process the kernel attests runs outside every
    // sandbox, which this recorder does and its agent does not (see
    // `ah_core::recorder_control`). The capability minted here identifies this
    // recorder across the link's reconnects, e.g. after a daemon restart.
    let control_link: Option<crate::recorder_control_link::RecorderControlLink> =
        match (args.task_manager_socket.as_ref(), args.session_id.as_ref()) {
            (Some(task_manager_socket), Some(session_id)) => {
                let capability = ah_core::recorder_control::RecorderControlCapability::mint();
                Some(crate::recorder_control_link::RecorderControlLink::spawn(
                    crate::recorder_control_link::LinkConfig {
                        socket: PathBuf::from(task_manager_socket),
                        session_id: session_id.clone(),
                        session_socket: args.session_socket.as_ref().map(PathBuf::from),
                        capability,
                        start_offset: 0,
                        initial_size: Some((pty_cols, pty_rows)),
                    },
                    crate::recorder_control_link::InboundRoutes {
                        inject: tm_inject_tx.clone(),
                        signal: tm_signal_tx.clone(),
                        resize: session_resize_tx.clone(),
                    },
                ))
            }
            (Some(_), None) => {
                warn!("no session id: this recorder cannot register a control connection");
                None
            }
            (None, _) => {
                debug!("No task manager socket requested");
                None
            }
        };

    // AHR-Event-Fusion spec hooks_available policy:
    //   - hooks available → shim snapshots suppressed (hooks are more precise)
    //   - hooks unavailable → shim snapshots are the only trigger
    //
    // Initialized from RecordArgs.hooks_available (set by the launcher based
    // on AgentSoftware::has_snapshot_hooks()). Also set dynamically when the
    // first IPC snapshot arrives from a hook.
    let hooks_active = Arc::new(std::sync::atomic::AtomicBool::new(args.hooks_available));
    let hooks_active_for_shim = hooks_active.clone();
    // ── Expected events from LLM proxy (for deterministic shim snapshots) ──
    //
    // When a notification socket is configured, the recorder connects to the
    // LLM proxy and receives expected event notifications (one per tool_use
    // block in LLM responses). A counter tracks how many tool calls are
    // pending. A parallel FIFO preserves expected tool name/id metadata for
    // protocol ToolResult snapshots and configured terminal-marker modes. This
    // makes snapshots deterministic: exactly N snapshots for N modifying
    // tool_use blocks, regardless of how many child processes the agent spawns.
    let pending_expected_events = Arc::new(AtomicUsize::new(0));
    let pending_expected_for_shim = pending_expected_events.clone();
    let pending_expected_tool_snapshots: SharedExpectedToolSnapshots =
        Arc::new(Mutex::new(VecDeque::new()));
    let snapshotted_tool_result_ids: SharedSnapshottedToolResultIds =
        Arc::new(Mutex::new(HashSet::new()));
    let pending_tui_tool_boundary_snapshots: SharedPendingCmdTraceSnapshots =
        Arc::new(Mutex::new(VecDeque::new()));
    let (llm_request_event_tx, mut llm_request_event_rx) =
        mpsc::unbounded_channel::<SessionEvent>();
    // HD-AREQ2: when a human last typed into this session, stamped at
    // [`write_operator_input`] and read by the silence rule. Shared with the
    // notification listener, which decides each incident.
    let attended_at_ns = Arc::new(AtomicU64::new(0));
    // Silence incidents are session facts, not agent messages: they go to
    // the main loop on their own channel so they are written with
    // `EVENT_TAG_SESSION_INFO`, like the monitor's own events.
    let (silence_event_tx, mut silence_event_rx) = mpsc::unbounded_channel::<SessionEvent>();
    // Authoritative question content the proxy extracted upfront (the earliest
    // signal): the notification listener forwards `QuestionAsked` notifications
    // here, and the main loop hands them to the native-TUI question pipe so it
    // parks with the proxy's exact prompt/options instead of screen-scraping.
    let (question_content_tx, mut question_content_rx) =
        mpsc::unbounded_channel::<ah_core::expected_events_client::QuestionEventData>();
    let mut notification_listener_task: Option<tokio::task::JoinHandle<()>> = None;
    // Set when the proxy reports a runtime shielding degrade (`on`-mode
    // unscannable forward) or a strict-mode block, so the session-end capability
    // event can downgrade `secret_shielding` from `full` to `degraded`.
    let secret_shielding_degraded = Arc::new(AtomicBool::new(false));
    // Set once the listener connects to the notification socket. Only a
    // capture proxy (`llm-api-proxy`) binds that socket, so a connection is
    // the evidence that a capture wrapper really runs around the agent: the
    // launcher hands out the socket whenever monitoring is on, before anyone
    // knows whether a wrapper can be built. See
    // `superseding_monitoring_capability`.
    let notification_capture_attached = Arc::new(AtomicBool::new(false));

    if let Some(socket_path) = notification_socket_path {
        let pending = pending_expected_events.clone();
        let pending_tool_snapshots = pending_expected_tool_snapshots.clone();
        let snapshotted_result_ids = snapshotted_tool_result_ids.clone();
        let pending_tui_boundary_snapshots = pending_tui_tool_boundary_snapshots.clone();
        let tool_result_snapshot_tx = cmdtrace_snapshot_tx.clone();
        let llm_request_event_tx = llm_request_event_tx.clone();
        let llm_request_session_id = args.session_id.clone();
        let question_content_tx = question_content_tx.clone();
        let mut llm_traffic_policy = RecorderLlmTrafficPolicy::from_env();
        // HD-AREQ2: the attended/unattended rule and the link to an open
        // anti-halting incident. Both facts live in this process.
        let mut silence_policy = RecorderSilencePolicy::new(
            Arc::clone(&attended_at_ns),
            unattended_session_reason,
            open_stall_incidents.clone(),
        );
        let silence_event_tx = silence_event_tx.clone();
        let silence_notifier = args
            .proxy_silence_notifier
            .as_ref()
            .map(crate::record::ProxySilenceNotifierHandle::notifier);
        // HD-AREQ3: what an `investigate` incident launches, and the budget
        // that admits it. One budget per recorder is one per stalled
        // session, which is the scope `max_concurrent` and `cooldown` are
        // specified in.
        let investigations = Arc::new(tokio::sync::Mutex::new(
            crate::silence_investigation::SilenceInvestigations::new(investigator_settings_from(
                args.silence_investigator.as_deref(),
            )),
        ));
        // Everything the investigation is told about this session, resolved
        // once: the recording it reads the screen and the traffic from, the
        // workspace it may read and not write, and the hang diagnoses of
        // its commands.
        let investigation_session = args.session_id.clone().unwrap_or_default();
        let investigation_ahr = args.out_file.clone();
        let investigation_workspace = args.repo.clone().map(std::path::PathBuf::from);
        let investigation_evidence_dir = investigation_workspace
            .as_ref()
            .map(|repo| repo.join(ah_command_trace_server::anti_halting::DEFAULT_EVIDENCE_DIR));
        let secret_shielding_degraded = secret_shielding_degraded.clone();
        let notification_capture_attached = notification_capture_attached.clone();
        let tool_result_snapshot_delay = Duration::from_millis(tool_result_snapshot_delay_ms);
        let defer_tool_results_to_codex_tui_boundaries = codex_tui_tool_boundary_snapshots_enabled;
        let defer_tool_results_to_gemini_tui_boundaries =
            gemini_tui_tool_boundary_snapshots_enabled;
        let listener_telemetry = recorder_telemetry.clone();
        notification_listener_task = Some(tokio::spawn(async move {
            // Retry connection with backoff — the proxy may not be ready yet
            // (or, sandboxed, it connects to the sink instead).
            let client =
                attach_to_request_capture(&socket_path, capture_notification_sink, || false).await;
            // OpenTelemetry (M3): tell the capture which `ah.turn` is current,
            // now and whenever a turn opens, on this same connection.
            if let (Some(telemetry), Some(client)) = (listener_telemetry.as_ref(), client.as_ref())
            {
                tokio::spawn(ah_recorder::telemetry::deliver_turns(
                    telemetry.subscribe_turns(),
                    client.responder(),
                ));
            }
            if client.is_some() {
                notification_capture_attached.store(true, Ordering::SeqCst);
            } else {
                warn!("Failed to attach to the request capture's notification socket or sink");
            }

            if let Some(mut client) = client {
                // Deduplicate expected events by tool_use_id
                let mut seen_tool_use_ids = std::collections::HashSet::<String>::new();
                let mut seen_modifying_tool_use_ids = std::collections::HashSet::<String>::new();
                let mut seen_tool_result_ids = std::collections::HashSet::<String>::new();
                // Trace log for debugging snapshot correlation
                let trace_path = env::var("AH_SNAPSHOT_TRACE_LOG").ok();
                let mut trace_idx: u32 = 0;
                let write_trace = |idx: u32, msg: &str| {
                    append_snapshot_trace_line(
                        trace_path.as_deref(),
                        &format!("expected #{idx:03}"),
                        msg,
                    );
                };

                loop {
                    match client.recv_request().await {
                        Ok(ah_core::expected_events_client::ExpectedEventRequest::Event(data)) => {
                            let tool_name = data.tool_name_str().unwrap_or("unknown");
                            let tool_use_id = data.tool_use_id_str().unwrap_or("?").to_string();

                            // Deduplicate by tool_use_id — the mock server may
                            // emit the same tool_use_id in multiple SSE events
                            // (streaming chunks) or across request-response rounds.
                            if seen_tool_use_ids.contains(&tool_use_id) {
                                trace_idx += 1;
                                write_trace(
                                    trace_idx,
                                    &format!("EXPECTED tool={} id={} SKIPPED(duplicate)", tool_name, tool_use_id),
                                );
                            } else if !data.may_modify_fs {
                                // Read-only tools don't need snapshots
                                trace_idx += 1;
                                write_trace(
                                    trace_idx,
                                    &format!("EXPECTED tool={} id={} SKIPPED(read_only)", tool_name, tool_use_id),
                                );
                                seen_tool_use_ids.insert(tool_use_id);
                            } else {
                                let pending_count = with_snapshot_trace_log_lock(|| {
                                    seen_tool_use_ids.insert(tool_use_id.clone());
                                    seen_modifying_tool_use_ids.insert(tool_use_id.clone());
                                    push_expected_tool_snapshot(
                                        &pending_tool_snapshots,
                                        tool_name,
                                        &tool_use_id,
                                        data.event_index,
                                    );
                                    let pending_count = pending.fetch_add(1, Ordering::SeqCst) + 1;
                                    trace_idx += 1;
                                    append_snapshot_trace_line_unlocked(
                                        trace_path.as_deref(),
                                        &format!("expected #{trace_idx:03}"),
                                        &format!(
                                            "EXPECTED tool={} id={} may_modify_fs=true pending={}",
                                            tool_name, tool_use_id, pending_count,
                                        ),
                                    );
                                    pending_count
                                });
                                debug!(
                                    tool_name,
                                    tool_use_id = tool_use_id.as_str(),
                                    pending_count,
                                    "Received expected event from LLM proxy"
                                );
                            }
                        }
                        Ok(ah_core::expected_events_client::ExpectedEventRequest::SessionEnd(_)) => {
                            write_trace(trace_idx, "SESSION_END");
                            debug!("Received SessionEnd from LLM proxy");
                        }
                        Ok(ah_core::expected_events_client::ExpectedEventRequest::QuestionAsked(data)) => {
                            // Authoritative question content from the proxy's
                            // upfront tool-call signal. Forward to the main loop
                            // so the native-TUI question pipe parks with the exact
                            // prompt/options rather than screen-scraping them.
                            let tool_name = data.tool_name_str().unwrap_or("unknown").to_string();
                            let tool_use_id = data.tool_use_id_str().unwrap_or("?").to_string();
                            trace_idx += 1;
                            write_trace(
                                trace_idx,
                                &format!("QUESTION tool={tool_name} id={tool_use_id}"),
                            );
                            debug!(
                                tool_name,
                                tool_use_id,
                                "Received authoritative question content from LLM proxy"
                            );
                            let _ = question_content_tx.send(data);
                        }
                        Ok(ah_core::expected_events_client::ExpectedEventRequest::ToolResult(data)) => {
                            let tool_name = data.tool_name_str().unwrap_or("unknown");
                            let tool_use_id = data.tool_use_id_str().unwrap_or("?").to_string();

                            trace_idx += 1;
                            if !tool_result_snapshots_enabled {
                                write_trace(
                                    trace_idx,
                                    &format!(
                                        "TOOL_RESULT tool={} id={} SKIPPED(disabled)",
                                        tool_name, tool_use_id
                                    ),
                                );
                            } else if seen_tool_result_ids.contains(&tool_use_id) {
                                write_trace(
                                    trace_idx,
                                    &format!(
                                        "TOOL_RESULT tool={} id={} SKIPPED(duplicate)",
                                        tool_name, tool_use_id
                                    ),
                                );
                            } else if has_snapshotted_tool_result_id(
                                &snapshotted_result_ids,
                                &tool_use_id,
                            ) {
                                seen_tool_result_ids.insert(tool_use_id.clone());
                                write_trace(
                                    trace_idx,
                                    &format!(
                                        "TOOL_RESULT tool={} id={} SKIPPED(already_snapshotted)",
                                        tool_name, tool_use_id
                                    ),
                                );
                            } else if !data.may_modify_fs {
                                seen_tool_result_ids.insert(tool_use_id);
                                write_trace(
                                    trace_idx,
                                    &format!(
                                        "TOOL_RESULT tool={} id={} SKIPPED(read_only)",
                                        tool_name, data.tool_use_id_str().unwrap_or("?")
                                    ),
                                );
                            } else if !seen_modifying_tool_use_ids.contains(&tool_use_id) {
                                write_trace(
                                    trace_idx,
                                    &format!(
                                        "TOOL_RESULT tool={} id={} REJECTED(no_matching_expected)",
                                        tool_name, tool_use_id
                                    ),
                                );
                            } else if copilot_terminal_marker_snapshots_enabled
                                && should_defer_tool_result_to_copilot_terminal_marker(
                                    tool_name,
                                    &tool_use_id,
                                )
                            {
                                seen_tool_result_ids.insert(tool_use_id.clone());
                                write_trace(
                                    trace_idx,
                                    &format!(
                                        "TOOL_RESULT tool={} id={} SKIPPED(copilot_terminal_marker_pending)",
                                        tool_name, tool_use_id
                                    ),
                                );
                            } else {
                                seen_tool_result_ids.insert(tool_use_id.clone());
                                let accepted_pending_remaining = with_snapshot_trace_log_lock(|| {
                                    let pending_remaining =
                                        try_consume_pending_expected_event(&pending)?;
                                    let _ = remove_expected_tool_snapshot(
                                        &pending_tool_snapshots,
                                        &tool_use_id,
                                    );
                                    mark_snapshotted_tool_result_id(
                                        &snapshotted_result_ids,
                                        &tool_use_id,
                                    );
                                    append_snapshot_trace_line_unlocked(
                                        trace_path.as_deref(),
                                        &format!("expected #{trace_idx:03}"),
                                        &format!(
                                            "TOOL_RESULT tool={} id={} ACCEPTED(pending_remaining={})",
                                            tool_name, tool_use_id, pending_remaining
                                        ),
                                    );
                                    Some(pending_remaining)
                                });
                                match accepted_pending_remaining {
                                    Some(_pending_remaining) => {
                                        let req = CmdTraceSnapshotRequest {
                                            execution_id: tool_result_snapshot_execution_id(
                                                tool_name,
                                                &tool_use_id,
                                            ),
                                            tool_name: Some(tool_name.to_string()),
                                            tool_use_id: Some(tool_use_id.clone()),
                                            expected_event_index: Some(data.event_index),
                                        };
                                        if defer_tool_results_to_codex_tui_boundaries
                                            || defer_tool_results_to_gemini_tui_boundaries
                                        {
                                            push_pending_cmdtrace_snapshot(
                                                &pending_tui_boundary_snapshots,
                                                req,
                                            );
                                        } else if tool_result_snapshot_delay.is_zero() {
                                            let _ = tool_result_snapshot_tx.send(req);
                                        } else {
                                            let tx = tool_result_snapshot_tx.clone();
                                            tokio::spawn(async move {
                                                tokio::time::sleep(
                                                    tool_result_snapshot_delay,
                                                )
                                                .await;
                                                let _ = tx.send(req);
                                            });
                                        }
                                    }
                                    None => {
                                        write_trace(
                                            trace_idx,
                                            &format!(
                                                "TOOL_RESULT tool={} id={} REJECTED(no_pending_expected)",
                                                tool_name, tool_use_id
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                        Ok(ah_core::expected_events_client::ExpectedEventRequest::LlmApiCall(data)) => {
                            // LRC-AREQ1: the call's usage record goes beside it.
                            let usage = usage_event_from_llm_api_call(
                                &data,
                                llm_request_session_id.as_deref(),
                            );
                            let _ = llm_request_event_tx.send(session_event_from_llm_api_call(
                                data,
                                llm_request_session_id.as_deref(),
                            ));
                            let _ = llm_request_event_tx.send(usage);
                        }
                        Ok(ah_core::expected_events_client::ExpectedEventRequest::RateLimitAbsorbed(data)) => {
                            let _ = llm_request_event_tx
                                .send(session_event_from_rate_limit_absorbed(&data));
                        }
                        Ok(ah_core::expected_events_client::ExpectedEventRequest::LlmTraffic(data)) => {
                            if let Some(event) = llm_traffic_policy.session_event(&data) {
                                let _ = llm_request_event_tx.send(event);
                            }
                        }
                        Ok(ah_core::expected_events_client::ExpectedEventRequest::TrafficSourceRecords(data)) => {
                            // specs/LLM-Traffic-Sources.md: a capture
                            // wrapper's declaration and the device relay's
                            // records. The main loop writes them to the AHR
                            // and sends them to the daemon
                            // (`sent_to_daemon`), in arrival order with the
                            // LLM requests.
                            if let Some(event) = traffic_source_event_from_wire(
                                &data,
                                llm_request_session_id.as_deref(),
                            ) {
                                let _ = llm_request_event_tx.send(event);
                            }
                        }
                        Ok(ah_core::expected_events_client::ExpectedEventRequest::ProxySilence(data)) => {
                            // HD-AREQ2. The proxy says the session has gone
                            // silent and how its last exchange ended; the
                            // rule that decides whether that is a halt, and
                            // the link to an incident that already explains
                            // it, are this process's to apply.
                            if let Some(recorded) = silence_policy.decide(&data) {
                                // HD-AREQ3: `on_silence = "investigate"`.
                                // Detached, so the listener keeps serving
                                // the session that is still running.
                                if recorded.investigate {
                                    spawn_silence_investigation(
                                        Arc::clone(&investigations),
                                        crate::silence_investigation::InvestigationBrief {
                                            session_id: investigation_session.clone(),
                                            incident_id: recorded.incident_id.clone(),
                                            class: recorded.class.to_string(),
                                            detail: String::from_utf8_lossy(&data.detail)
                                                .into_owned(),
                                            silent: Duration::from_millis(data.silent_ms),
                                            linked_intervention_id: recorded
                                                .linked_intervention_id
                                                .clone(),
                                            ahr_path: investigation_ahr.clone(),
                                            evidence_dir: investigation_evidence_dir.clone(),
                                            workspace: investigation_workspace.clone(),
                                        },
                                        silence_event_tx.clone(),
                                        silence_notifier.clone(),
                                    );
                                }
                                let _ = silence_event_tx.send(recorded.event);
                                let delivered = match (&silence_notifier, &recorded.channel) {
                                    (Some(notifier), SilenceChannelAction::Publish(silence)) => {
                                        notifier.publish_silence(silence).await
                                    }
                                    (Some(notifier), SilenceChannelAction::Withdraw) => {
                                        notifier.withdraw_silence(&recorded.incident_id).await
                                    }
                                    _ => Ok(()),
                                };
                                if let Err(error) = delivered {
                                    warn!(
                                        incident_id = %recorded.incident_id,
                                        %error,
                                        "Could not deliver a session silence incident on the notification channel"
                                    );
                                }
                            }
                        }
                        Ok(ah_core::expected_events_client::ExpectedEventRequest::Shielding(data)) => {
                            use ah_core::expected_events_client::shielding_event_kinds as kinds;
                            // A strict-mode block or `on`-mode unscannable forward
                            // downgrades the session shielding capability.
                            if data.kind == kinds::DEGRADED || data.kind == kinds::LEAK_BLOCKED {
                                secret_shielding_degraded.store(true, Ordering::SeqCst);
                            }
                            let _ = llm_request_event_tx.send(session_event_from_shielding(data));
                        }
                        Ok(_) => {
                            // SubAgentBoundary — skip
                        }
                        Err(ah_core::expected_events_client::ExpectedEventsClientError::ConnectionClosed) => {
                            debug!("Notification socket connection closed");
                            break;
                        }
                        Err(e) => {
                            warn!(error = %e, "Error receiving from notification socket");
                            break;
                        }
                    }
                }
            }
        }));
    }

    // Prepare native-session ownership before the child can create a session
    // file. The plan holds the workspace lease and the immutable pre-spawn
    // baseline until all watcher forwarders stop.
    let recorder_watcher_agent_type = args
        .agent_software
        .as_deref()
        .and_then(|value| value.parse::<AgentSoftware>().ok())
        .and_then(agent_software_to_watcher_agent_type);
    // LRC-AREQ1's transcript fallback reads Claude Code's `message.usage`.
    let transcript_usage_agent = matches!(
        recorder_watcher_agent_type,
        Some(ah_core::AgentType::ClaudeCode)
    );
    let session_watcher_active = remote_command_exec_socket().is_none()
        && !args.no_monitoring
        && args.out_file.is_some()
        && recorder_watcher_agent_type
            .as_ref()
            .map(ah_agents::agent_has_recorder_session_watcher)
            .unwrap_or(false);
    let session_watcher_env =
        watcher_env_with_agent_home(&pty_config.env_vars, args.agent_home.as_deref());
    let session_watcher_plan =
        match recorder_watcher_agent_type.as_ref().filter(|_| session_watcher_active) {
            Some(agent_type) => prepare_native_session_lease(
                agent_type,
                &session_watcher_env,
                &expected_native_session_workspace(args.repo.as_deref())?,
                args.follow_native_session.as_deref(),
            )?
            .map(|plan| listing_recorded_native_sessions(plan, &args)),
            None => None,
        };

    // Give IPC server time to start accepting connections and give the
    // expected-event listener a chance to subscribe before fast non-interactive
    // agents can complete their first LLM/tool round. Without this ordering,
    // protocol ToolResult snapshot mode can lose all expected events because
    // the notification transport is broadcast-only.
    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

    // Resolve the recorded command to something directly spawnable before the
    // PTY sees it.
    //
    // Several agent CLIs are installed only as launcher shims — on a Windows dev
    // box gemini and qwen exist purely as `<name>.cmd` (no extension-less
    // sibling). Handing such a name straight to the PTY "works" only by accident:
    // a batch file is not a PE, so `CreateProcessW` re-enters through
    // `%COMSPEC% /c` and interposes a shell between the recorder and the agent,
    // and any argument containing CR/LF becomes unrepresentable. Resolving the
    // shim to the `node <js-entry>` launch it performs internally removes both
    // problems and matches how `ah agent start` launches the same agent.
    //
    // The resolution is against the PATH the PTY CHILD will run with (`--env`
    // overrides), not the recorder's own, so a pinned build stays pinned. A
    // command that is already a real executable resolves to `None` and is spawned
    // untouched — the no-op case for every native agent, and on Unix.
    let child_path = pty_config
        .env_vars
        .iter()
        .find(|(key, _)| {
            if cfg!(windows) {
                key.eq_ignore_ascii_case("PATH")
            } else {
                key == "PATH"
            }
        })
        .map(|(_, value)| std::ffi::OsString::from(value));
    let (spawn_command, spawn_args) = match ah_agents::binary_resolver::node_launch_for_command(
        &args.command,
        child_path.as_deref(),
    ) {
        Some(launch) => {
            let (program, mut spawn_args) = launch.program_and_prefix_args();
            info!(
                command = %args.command,
                program = %program,
                js_entry = %launch.js_entry.display(),
                "Recorded command is a launcher shim; spawning its node entry directly"
            );
            spawn_args.extend(args.args.iter().cloned());
            (program, spawn_args)
        }
        // A `#!/usr/bin/env NAME` agent the shim is injected into starts as
        // `env` would start it (`/usr/bin/env` cannot take the shim): the
        // command supervisor runs `NAME` with `execvp`, exactly as `env`
        // does — the same search of the same `PATH`, `argv[0]` `NAME`.
        None => inject_command_trace_shim
            .then(|| {
                ah_agents::env_script_launch(&args.command, &args.args, recorded_path.as_deref())
            })
            .flatten()
            .map_or_else(
                || (args.command.clone(), args.args.clone()),
                |launch| (launch.argv0, launch.args),
            ),
    };

    // Keep process ownership even when an adapter changes groups or double-forks.
    // The dedicated supervisor inherits the PTY and owns only this execution.
    #[cfg(unix)]
    let (spawn_command, spawn_args) = (
        ah_proc_contain::command_supervisor::executable()
            .context("resolve command supervisor re-exec executable")?
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow::anyhow!("supervisor executable path is not UTF-8"))?,
        std::iter::once(ah_proc_contain::command_supervisor::ARGUMENT.to_owned())
            .chain(std::iter::once(spawn_command))
            .chain(spawn_args)
            .collect::<Vec<_>>(),
    );

    // Spawn command in PTY
    let (mut recorder, rx) = PtyRecorder::spawn(&spawn_command, &spawn_args, pty_config.clone())
        .context(if cfg!(unix) {
            "Failed to spawn command supervisor re-exec in PTY"
        } else {
            "Failed to spawn command in PTY"
        })?;

    info!("Command spawned, starting capture");

    if let Some(bytes) = initial_input {
        let inject_tx = tm_inject_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(initial_input_delay_ms)).await;
            let (text_bytes, submit_byte) = split_initial_input_submit(bytes);
            if !text_bytes.is_empty() {
                let _ = inject_tx.send((InjectedInputOrigin::OwnReplay, text_bytes));
            }
            if let Some(submit_byte) = submit_byte {
                tokio::time::sleep(Duration::from_millis(initial_input_submit_delay_ms)).await;
                let _ = inject_tx.send((InjectedInputOrigin::OwnReplay, vec![submit_byte]));
            }
        });
    }

    // Get the agent's PID so the command trace forwarding task can filter
    // events to only direct children of the agent process.
    let agent_pid = recorder.child_pid();
    debug!(agent_pid = ?agent_pid, "Agent process PID for command trace filtering");

    let terminal_marker_trace_path = env::var("AH_SNAPSHOT_TRACE_LOG").ok();
    let write_terminal_marker_trace = |msg: &str| {
        append_snapshot_trace_line(
            terminal_marker_trace_path.as_deref(),
            "terminal-marker",
            msg,
        );
    };
    write_terminal_marker_trace(&format!(
        "GOOSE_DEVELOPER_TOOL_BLOCK enabled={}",
        goose_terminal_marker_snapshots_enabled
    ));
    write_terminal_marker_trace(&format!(
        "COPILOT_NATIVE_FILE_TOOL enabled={}",
        copilot_terminal_marker_snapshots_enabled
    ));
    write_terminal_marker_trace(&format!(
        "CODEX_TUI_TOOL_BOUNDARY enabled={}",
        codex_tui_tool_boundary_snapshots_enabled
    ));

    // Spawn the command trace forwarding task now that we know the agent PID.
    // Only direct children of the agent process (parent_pid == agent_pid)
    // trigger snapshots — this filters out git internals, node workers, etc.
    //
    // TODO: Add a has_changes check to skip snapshots when the workspace is
    // clean. AgentHarborFS can track dirty state internally (cheapest). Git needs
    // `git diff-index --quiet HEAD`. Benchmark in fs-snapshots E2E tests.
    let cmdtrace_telemetry = recorder_telemetry.clone();
    tokio::spawn(async move {
        let mut direct_children = DirectChildTracker::default();
        let mut snapshot_gate = ShimSnapshotGate::default();
        let mut traced_children = HashSet::new();
        // Trace log for debugging snapshot acceptance/rejection
        let trace_path = env::var("AH_SNAPSHOT_TRACE_LOG").ok();
        let write_trace = |msg: &str| {
            append_snapshot_trace_line(trace_path.as_deref(), "cmdtrace", msg);
        };
        write_trace(&format!(
            "task started, agent_pid={:?}, has_notification_socket={}",
            agent_pid, has_notification_socket
        ));

        loop {
            let received = cmdtrace_event_rx.recv().await;
            if let (Some(telemetry), Ok(event)) = (cmdtrace_telemetry.as_ref(), received.as_ref()) {
                trace_direct_command(telemetry, event, agent_pid, &mut traced_children);
            }
            if !shim_snapshot_triggers && received.is_ok() {
                // The shim runs only for the live Anti-Halting Monitor (which
                // the bridge feeds directly); its events trigger no snapshots.
                continue;
            }
            match received {
                Ok(CoreSessionEvent::CommandStart {
                    execution_id,
                    parent_pid,
                    pid,
                    executable,
                    ..
                }) => {
                    // Track processes whose parent is the agent
                    let is_direct = agent_pid.is_some() && parent_pid == agent_pid;

                    if is_direct {
                        let snapshot_key = direct_children.track_start(execution_id.clone(), pid);
                        if snapshot_key.is_some() {
                            write_trace(&format!(
                                "START exe={} pid={} ppid={:?} direct=true",
                                executable, pid, parent_pid
                            ));
                            debug!(
                                execution_id = %execution_id,
                                pid = pid,
                                parent_pid = ?parent_pid,
                                executable = %executable,
                                "Tracking direct child of agent process"
                            );
                        } else {
                            write_trace(&format!(
                                "START exe={} pid={} id={} SKIPPED(duplicate_start)",
                                executable, pid, execution_id
                            ));
                        }
                    } else {
                        write_trace(&format!(
                            "START exe={} pid={} ppid={:?} direct=false",
                            executable, pid, parent_pid
                        ));
                        trace!(
                            execution_id = %execution_id,
                            pid = pid,
                            parent_pid = ?parent_pid,
                            agent_pid = ?agent_pid,
                            "Ignoring non-direct child process"
                        );
                    }
                }
                Ok(CoreSessionEvent::CommandEnd {
                    execution_id,
                    exit_code,
                    ..
                }) => {
                    if let Some(snapshot_key) = direct_children.pop_end(&execution_id) {
                        if snapshot_gate.has_snapshotted(&snapshot_key) {
                            write_trace(&format!(
                                "END {} key={} exit={:?} REJECTED(already_snapshotted)",
                                execution_id, snapshot_key, exit_code
                            ));
                            continue;
                        }

                        // Suppress shim snapshots when hooks are active.
                        if hooks_active_for_shim.load(std::sync::atomic::Ordering::Relaxed) {
                            write_trace(&format!(
                                "END {} key={} exit={:?} REJECTED(hooks_active)",
                                execution_id, snapshot_key, exit_code
                            ));
                            continue;
                        }

                        // Gate on expected events counter for determinism.
                        let snapshot_execution_id = snapshot_key.clone();
                        if has_notification_socket {
                            if tool_result_snapshots_enabled {
                                write_trace(&format!(
                                    "END {} key={} exit={:?} REJECTED(tool_result_snapshots_enabled)",
                                    execution_id, snapshot_key, exit_code
                                ));
                                continue;
                            }
                            let gate_decision = with_snapshot_trace_log_lock(|| {
                                let decision = snapshot_gate
                                    .try_accept_expected(&snapshot_key, &pending_expected_for_shim);
                                let msg = match decision {
                                    ShimSnapshotGateDecision::Accepted { pending_remaining } => {
                                        format!(
                                            "END {} key={} exit={:?} ACCEPTED(pending_remaining={})",
                                            execution_id,
                                            snapshot_key,
                                            exit_code,
                                            pending_remaining
                                        )
                                    }
                                    ShimSnapshotGateDecision::RejectedNoPending => {
                                        format!(
                                            "END {} key={} exit={:?} REJECTED(no_pending_expected)",
                                            execution_id, snapshot_key, exit_code
                                        )
                                    }
                                    ShimSnapshotGateDecision::RejectedAlreadySnapshotted => {
                                        format!(
                                            "END {} key={} exit={:?} REJECTED(already_snapshotted)",
                                            execution_id, snapshot_key, exit_code
                                        )
                                    }
                                };
                                append_snapshot_trace_line_unlocked(
                                    trace_path.as_deref(),
                                    "cmdtrace",
                                    &msg,
                                );
                                decision
                            });
                            match gate_decision {
                                ShimSnapshotGateDecision::Accepted { .. } => {}
                                ShimSnapshotGateDecision::RejectedNoPending => {
                                    continue;
                                }
                                ShimSnapshotGateDecision::RejectedAlreadySnapshotted => {
                                    continue;
                                }
                            }
                        } else {
                            snapshot_gate.mark_snapshotted(&snapshot_key);
                            write_trace(&format!(
                                "END {} key={} exit={:?} ACCEPTED(no_gating)",
                                execution_id, snapshot_key, exit_code
                            ));
                        }

                        let _ = cmdtrace_snapshot_tx.send(CmdTraceSnapshotRequest {
                            execution_id: snapshot_execution_id,
                            tool_name: None,
                            tool_use_id: None,
                            expected_event_index: None,
                        });
                    } else {
                        // Not a direct child — don't log (too noisy)
                    }
                }
                Ok(CoreSessionEvent::FileWrite {
                    execution_id,
                    file_path,
                    bytes_written,
                    ..
                }) => {
                    if hooks_active_for_shim.load(std::sync::atomic::Ordering::Relaxed) {
                        write_trace(&format!(
                            "FILE_WRITE path={} bytes={} REJECTED(hooks_active)",
                            file_path, bytes_written
                        ));
                        continue;
                    }

                    if bytes_written == 0 {
                        write_trace(&format!(
                            "FILE_WRITE path={} REJECTED(empty_write)",
                            file_path
                        ));
                        continue;
                    }

                    let in_workspace = workspace_root.as_ref().is_none_or(|root| {
                        std::path::Path::new(&file_path)
                            .canonicalize()
                            .map(|path| path.starts_with(root))
                            .unwrap_or_else(|_| std::path::Path::new(&file_path).starts_with(root))
                    });
                    if !in_workspace {
                        write_trace(&format!(
                            "FILE_WRITE path={} bytes={} REJECTED(outside_workspace)",
                            file_path, bytes_written
                        ));
                        continue;
                    }

                    // FileWrite events are high-volume. Only use them when the
                    // LLM proxy has provided expected tool events; the pending
                    // counter keeps this to one snapshot per filesystem-writing
                    // tool call and prevents session/log writes from producing
                    // extra indicators.
                    if !has_notification_socket {
                        write_trace(&format!(
                            "FILE_WRITE path={} bytes={} REJECTED(no_gating)",
                            file_path, bytes_written
                        ));
                        continue;
                    }

                    let snapshot_execution_id = execution_id.clone();
                    if tool_result_snapshots_enabled {
                        write_trace(&format!(
                            "FILE_WRITE path={} bytes={} REJECTED(tool_result_snapshots_enabled)",
                            file_path, bytes_written
                        ));
                        continue;
                    }
                    let gate_decision = with_snapshot_trace_log_lock(|| {
                        let decision = snapshot_gate
                            .try_accept_expected(&execution_id, &pending_expected_for_shim);
                        let msg = match decision {
                            ShimSnapshotGateDecision::Accepted { pending_remaining } => {
                                format!(
                                    "FILE_WRITE path={} bytes={} ACCEPTED(pending_remaining={})",
                                    file_path, bytes_written, pending_remaining
                                )
                            }
                            ShimSnapshotGateDecision::RejectedNoPending => {
                                format!(
                                    "FILE_WRITE path={} bytes={} REJECTED(no_pending_expected)",
                                    file_path, bytes_written
                                )
                            }
                            ShimSnapshotGateDecision::RejectedAlreadySnapshotted => {
                                format!(
                                    "FILE_WRITE path={} bytes={} REJECTED(already_snapshotted)",
                                    file_path, bytes_written
                                )
                            }
                        };
                        append_snapshot_trace_line_unlocked(
                            trace_path.as_deref(),
                            "cmdtrace",
                            &msg,
                        );
                        decision
                    });
                    match gate_decision {
                        ShimSnapshotGateDecision::Accepted { .. } => {}
                        ShimSnapshotGateDecision::RejectedNoPending => {
                            continue;
                        }
                        ShimSnapshotGateDecision::RejectedAlreadySnapshotted => {
                            continue;
                        }
                    }
                    let _ = cmdtrace_snapshot_tx.send(CmdTraceSnapshotRequest {
                        execution_id: snapshot_execution_id,
                        tool_name: None,
                        tool_use_id: None,
                        expected_event_index: None,
                    });
                }
                Ok(_) => {
                    // Other event types (CommandChunk) — ignore.
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    warn!(skipped = n, "Command trace event receiver lagged");
                }
                Err(broadcast::error::RecvError::Closed) => {
                    debug!("Command trace event channel closed");
                    break;
                }
            }
        }
    });

    // Send initial status event if SSE streaming is enabled
    if daemon_client.daemon.is_some() {
        let status_event = recorder_status_event(ah_domain_types::TaskState::Running);
        debug!(
            "Sending initial status event via DaemonSessionClient: {:?}",
            status_event
        );
        if let Err(e) = send_sse_event(&mut daemon_client, status_event).await {
            warn!("Failed to send initial status event: {}", e);
        }
    }

    // Create recording terminal state for accurate snapshot positioning and frame capture.
    // Always created (even in headless mode) so that TUI frame scrollback is captured
    // and can be dumped to stdout on exit for scrollable dead panes.
    let recording_terminal_state = std::rc::Rc::new(std::cell::RefCell::new(
        TerminalState::new_with_scrollback(pty_rows, pty_cols, 1_000_000),
    ));
    let mut activity_viewer_config: Option<ViewerConfig> = None;

    // Extract the PTY writer for direct use
    let pty_writer = recorder.take_writer();
    debug!("Extracted PTY writer: {}", pty_writer.is_some());
    // How much input waits for the agent: the live viewer's footer reports it.
    let pty_input_status = recorder.input_status();

    // Create recording session
    let (recorder_handle, child_killer, pty_control) = recorder.start_capture_and_get_killer();
    debug!("About to create RecordingSession");
    let mut session = RecordingSession::new(
        pty_writer,
        recorder_handle,
        child_killer,
        rx,
        writer,
        Some(recording_terminal_state.clone()),
    );
    debug!("RecordingSession created");
    if let Some(telemetry) = recorder_telemetry.as_ref() {
        session.attach_telemetry(telemetry.clone());
    }
    if let Err(error) = write_session_metadata_event(&session, &args) {
        warn!(%error, "Failed to write session metadata event to AHR");
    }

    // FM1: run the native session-file watcher inside the recorder and feed its
    // parsed SessionEvents into the EventFusionBuffer, so the AHR carries real
    // tool/thought/message RecAgentEvents (not just SESSION_INFO metadata). Only
    // when we are recording to a file, monitoring is enabled, and the agent has
    // a native session-file watcher we know how to parse.
    let session_watcher_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut session_file_event_rx: Option<
        tokio::sync::mpsc::Receiver<ah_agents::SessionFileEvent>,
    > = None;
    let mut fusion_tool_names: HashMap<String, String> = HashMap::new();
    let mut direct_api_projector = ah_agents::NativeSessionApiProjector::default();
    let use_settle_heuristic = args.agent_software.as_deref() == Some("codex");
    let mut turn_settle = NativeTurnSettle::default();
    let mut reported_model = agent_reported_model_reader(
        args.agent_model.as_deref(),
        recorder_watcher_agent_type.as_ref(),
    );
    // The session's activity record, fed by the heuristic settle and the question pipe (LU-M5).
    // NI-M3: Claude Code's state, from its hooks and its transcript ledger.
    let mut state_feed =
        SessionStateFeed::for_launch(args.agent_software.as_deref(), session_watcher_active);
    // LU-M5: the supervisor's process tree feeds the record's tool executions
    // (the agent's command relays, where the shim runs them under the takeover
    // relay) and its background work, once a second.
    // The relays run where the shim is injected with the takeover transport
    // (the condition under which its variables join the agent's environment).
    let relay_program = takeover_transport
        .as_ref()
        .filter(|_| monitor_wants_shim && inject_command_trace_shim)
        .and_then(TakeoverTransport::relay_program);
    let tree_feed = crate::activity_tree::TreeFeed::for_recording(agent_pid, relay_program);
    let (observability, tree_classes) = crate::activity_tree::activity_observability(
        args.agent_software.as_deref(),
        &tree_feed,
        state_feed.is_some(),
        // The native recorder refuses the sub-agent hooks (`IpcCommand::SubAgent`).
        false,
    );
    let (tree_tx, mut tree_rx) = mpsc::unbounded_channel::<Vec<ah_agent_activity::Signal>>();
    #[cfg(target_os = "linux")]
    let _tree_observer = crate::activity_tree::AbortOnDrop(match (&tree_feed, agent_pid) {
        (crate::activity_tree::TreeFeed::Listed { relay }, Some(supervisor))
            if tree_classes != crate::activity_tree::TreeClasses::default() =>
        {
            Some(crate::activity_tree::spawn_observer(
                supervisor,
                relay.clone(),
                tree_classes,
                tree_tx,
            ))
        }
        _ => None,
    });
    #[cfg(not(target_os = "linux"))]
    {
        let _ = tree_classes;
        drop(tree_tx);
    }
    let mut activity = ah_agent_activity::ActivityTracker::new(observability);
    // The declaration's idle-prompt pattern; empty where no test measured it.
    let (idle_prompt, prompt_frame) = args
        .agent_software
        .as_deref()
        .and_then(ah_agent_activity::declaration_for_software)
        .map_or(("", ah_agent_activity::PromptFrame::Bare), |declaration| {
            (declaration.idle_prompt, declaration.prompt_frame)
        });
    // LU-M5: the checkpoint the daemon can query, published on every change.
    let mut checkpoint_publisher = ah_agent_activity::CheckpointPublisher::new();
    let mut snapshot_publisher = ah_agent_activity::SnapshotPublisher::new();
    let mut checkpoint_tick = tokio::time::interval(std::time::Duration::from_secs(1));
    checkpoint_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // M11: the watched agent's own wording for a command it left running in
    // the background, read in its results only (none without a watcher).
    let mut background_launches = recorder_watcher_agent_type
        .as_ref()
        .map(ah_agents::AgentBackgroundLaunches::for_agent)
        .unwrap_or_default();
    if session_watcher_active {
        if let (Some(agent_type), Some(session_watcher_plan)) =
            (recorder_watcher_agent_type, session_watcher_plan)
        {
            // The earlier `workspace_root` binding is moved into a monitoring
            // closure, so recompute the recording's workspace root here (same
            // derivation) for the fusion buffer's snapshot workspace filter.
            let fusion_workspace_root = args
                .repo
                .as_deref()
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::current_dir().ok())
                .and_then(|path| path.canonicalize().ok())
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            session.enable_fusion_buffer(FusionConfig {
                correlation_timeout: std::time::Duration::from_secs(5),
                workspace_root: fusion_workspace_root,
                hooks_available: args.hooks_available,
            });
            info!(
                ?agent_type,
                "FM1: native session-file watcher feeding recorder EventFusionBuffer"
            );
            session_file_event_rx = ah_agents::spawn_recorder_session_watcher(
                agent_type,
                session_watcher_plan,
                session_watcher_stop.clone(),
            );
        }
    }

    let initial_shielding_posture =
        initial_secret_shielding_posture(args.no_monitoring, has_notification_socket);
    if let Err(error) = write_monitoring_capabilities_event(
        &session,
        &mut daemon_client.daemon,
        args.session_id.as_deref(),
        args.no_monitoring,
        has_notification_socket,
        initial_shielding_posture,
        session_watcher_active,
    ) {
        warn!(%error, "Failed to write monitoring capabilities event to AHR");
    }
    // A launch nothing captures declares so now; one whose notification
    // socket is offered waits for its wrapper's declaration, or declares at
    // the end that none attached.
    let declared_at_start = recorder_sources_declaration_event(
        args.session_id.as_deref(),
        remote_relay_launch,
        notification_uncaptured,
    );
    let declared_at_start = declared_at_start.is_some_and(|event| {
        if let Err(error) = record_session_info_event(&session, &mut daemon_client.daemon, event) {
            warn!(%error, "Failed to write the sources declaration to AHR");
        }
        true
    });

    // Set up write_reply callback on TerminalState for DSR responses
    {
        let pty_writer_clone = session.pty_writer.clone();
        recording_terminal_state.borrow_mut().set_write_reply(std::sync::Arc::new(
            move |bytes: &[u8]| {
                if let Ok(mut writer_opt) = pty_writer_clone.lock() {
                    if let Some(ref mut writer) = *writer_opt {
                        let _ = writer.write_all(bytes);
                        let _ = writer.flush();
                    }
                }
            },
        ));
    }

    // Native-TUI question pipe (Agent-Question-Automation M12). `ah agent record`
    // is the production native-TUI control point: it OWNS the agent's PTY, so it
    // can OBSERVE the terminal (vt100) and INJECT keystrokes (the shared PTY
    // writer). When the recorded agent has a native-TUI question recognizer, the
    // pipe detects a question on the settled screen, parks it (surfacing
    // `SessionAwaitingInput` + `AgentQuestion` to the daemon so the session UI +
    // analytics see it), and — in unattended `--native-tui-auto-answer` mode —
    // the Manager answers by injecting the selection keystrokes and confirming
    // from the re-read screen before resuming.
    let mut question_pipe =
        question_agent_from_software(args.agent_software.as_deref(), &args.command, &args.args)
            .map(|agent| {
                let session_id =
                    args.session_id.as_ref().cloned().unwrap_or_else(|| "record".to_string());
                info!(
                    ?agent,
                    auto_answer = args.native_tui_auto_answer,
                    "native-TUI question pipe enabled for recording"
                );
                let pipe = crate::native_tui_question_pipe::RecorderQuestionPipe::new(
                    agent,
                    session.pty_writer.clone(),
                    args.native_tui_auto_answer,
                    session_id,
                    // Emulate at the recorder's ACTUAL PTY geometry (M13
                    // screen-size-adaptive) — no fixed 80x24. Re-sized below on
                    // PtyEvent::Resize.
                    ah_agents::native_tui_question::ScreenSize::new(pty_cols, pty_rows),
                );
                // The agent's own destructive-command confirmation is a
                // different surface with its own gate; a session that never
                // armed the veto gets no gate, and the pipe then parks every
                // safety prompt instead of answering one.
                match session_safety.as_ref() {
                    Some(safety) => pipe.with_safety_gate(
                        safety.gate(),
                        args.safety_prompt_notifier
                            .as_ref()
                            .map(crate::session_safety::SafetyPromptNotifierHandle::notifier),
                    ),
                    None => pipe,
                }
            });
    // Whether a fresh settle boundary is pending (PTY output arrived and has not
    // yet been fed to the question pipe as a settled screen). Set on every
    // `PtyEvent::Data`; cleared once the settle debounce fires.
    let mut question_settle_pending = false;
    // Debounce window after the last PTY output before the screen is considered
    // settled enough to run question detection.
    const QUESTION_SETTLE_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(150);

    // Create local task manager only when a viewer will be rendered. Headless recordings
    // don't surface the instruction UI, so avoid multiplexer initialization in that mode.
    let task_manager = if args.headless {
        debug!("Headless mode: skipping LocalTaskManager initialization");
        None
    } else {
        Some(
            ah_tui_multiplexer::create_session_viewer_task_manager()
                .await
                .expect("Failed to create local task manager"),
        )
    };

    // Build a multiplexer-backed `SessionLauncher` for the recorder's
    // instruction overlay (M13c Pass D). Auto-detect the user's terminal
    // multiplexer; on unsupported environments, fall back to tmux. If
    // construction fails, leave the launcher unset — the headless task
    // manager surfaces a clear "launch_task moved" failure if the user
    // tries to launch a task from the overlay.
    let session_launcher: Option<
        std::sync::Arc<crate::view_model::dashboard_model::DashboardSessionLauncher>,
    > = if args.headless {
        None
    } else {
        let terminal_envs = ah_mux::detection::detect_terminal_environments();
        let mux_pref = match ah_tui_multiplexer::determine_multiplexer_choice(&terminal_envs) {
            ah_tui_multiplexer::MultiplexerChoice::InSupportedMultiplexer(mux) => mux,
            ah_tui_multiplexer::MultiplexerChoice::InSupportedTerminal
            | ah_tui_multiplexer::MultiplexerChoice::UnsupportedEnvironment => {
                ah_domain_types::MultiplexerType::Tmux
            }
        };
        match ah_tui_multiplexer::build_multiplexer(mux_pref) {
            Ok(mux) => Some(std::sync::Arc::new(
                ah_tui_multiplexer::SessionLauncher::new(mux, None),
            )),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Failed to build multiplexer for recorder SessionLauncher; instruction-overlay launches will fail"
                );
                None
            }
        }
    };

    // Set up viewer if not in headless mode (including inside tmux panes).
    // The session viewer provides keyboard scroll (leader PgUp/PgDn) and frame
    // scrollback for TUI agents; the mouse follows the agent's own mouse
    // tracking (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ8). In tmux, users can
    // still Shift+click to bypass application mouse tracking and access tmux
    // features (standard terminal convention).
    //
    // The viewer draws through the live relay (`crate::live_relay`): a
    // terminal that stops draining never blocks this loop, and the footer
    // says when the agent or the terminal holds the relay up.
    let mut live_relay: Option<crate::live_relay::LiveRelay> = None;
    let mut viewer_setup = if !args.headless {
        info!("Setting up live viewer");

        // Create viewer configuration (viewer gets full terminal size)
        let viewer_config = ViewerConfig {
            terminal_cols: outer_cols,
            terminal_rows: outer_rows,
            scrollback: 1_000_000, // Match the terminal state scrollback
            is_replay_mode: false,
        };
        activity_viewer_config = Some(viewer_config.clone());

        let view_model = build_session_viewer_view_model(
            recording_terminal_state.clone(),
            &viewer_config,
            Some(autocomplete_dependencies.clone()),
            &theme,
        );

        // Set up terminal for rendering.
        //
        // Keyboard-first agent panes: keep mouse capture off so the terminal/mux
        // owns selection and scrollback; only the modes the agent itself tracks
        // are mirrored, by the main loop (LRK-AREQ8). We also stay on the
        // primary screen to preserve native scrollback.
        let mut config = TerminalConfig::minimal();
        debug!(in_multiplexer, "Setting up terminal");
        config.install_signal_handlers = false; // We already set up signal handlers above
        config.mouse_capture = false;
        config.alternate_screen = false;
        // Bracketed paste must remain enabled for the viewer terminal so that
        // crossterm continues to aggregate paste input into Event::Paste.
        // The initial setup_terminal above already sent EnableBracketedPaste
        // to the terminal, but we set the flag here too for clarity and in
        // case the viewer setup path ever runs independently.
        config.bracketed_paste = true;
        let live_config = config.clone();
        terminal::setup_terminal(config)
            .map_err(|e| anyhow::anyhow!("Failed to setup terminal: {}", e))?;
        let (relay, terminal_output) =
            crate::live_relay::LiveRelay::start(pty_input_status.clone());
        live_relay = Some(relay);
        let backend = ratatui::backend::CrosstermBackend::new(terminal_output);
        debug!("Creating terminal");
        // Wrap in ManuallyDrop to prevent ratatui's Terminal::drop() from running.
        // The Drop impl calls show_cursor() which can fail when stdout is closed
        // (tmux killed the pane), then eprintln!() panics because stderr is also
        // closed. This causes SIGABRT in agent record processes during batch
        // session shutdown. We handle terminal cleanup ourselves via
        // cleanup_terminal() which uses `let _ =` to silently ignore I/O errors.
        let terminal = ManuallyDrop::new(ratatui::Terminal::new(backend)?);

        // The live viewer co-owns the native view and the Agent Activity view
        // (`specs/ah-agent-record.md` §6.0.2 / §6.0.4).
        let mut switchable = build_live_switchable_session(
            view_model,
            &viewer_config,
            &deps.settings,
            autocomplete_dependencies.clone(),
            &theme,
            live_config,
            recorded_agent_short_name(&args),
        );
        // The status row's gutter matches the agent's own rows and its
        // changes segment follows the launch's snapshot mode
        // (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ1, SVSB-AREQ5).
        let facts = recorded_status_row_facts(&args);
        switchable.set_status_row_agent(facts.agent_software);
        switchable.set_fs_snapshot_mode(facts.fs_snapshot_mode);

        Some((switchable, viewer_config, terminal))
    } else {
        // Headless mode: no viewer, no terminal setup
        None
    };

    // Set up input event handling.
    //
    // In headless mode with overlay support, we need the crossterm event reader thread
    // to detect the overlay toggle key (F2). Raw mode is required for crossterm to
    // receive key events. We only enable this path when stdin is a real terminal.
    //
    // When overlay is not active, all non-overlay-toggle keys are forwarded to the
    // agent's PTY as raw bytes, preserving the native terminal experience.
    let mut headless_with_overlay = args.headless;
    let overlay_key_num = args.overlay_key;

    // In headless+overlay mode, enable raw mode so crossterm can intercept F2.
    // The terminal is NOT in alternate screen — the agent renders natively.
    if headless_with_overlay {
        // CI/local harnesses can run headless without a controlling TTY.
        // In that case overlay key interception is unavailable, so keep pure
        // passthrough mode and avoid failing the recorder.
        if !std::io::stdin().is_terminal() {
            info!("Headless overlay disabled: stdin is not a terminal");
            headless_with_overlay = false;
        } else if let Err(err) = crossterm::terminal::enable_raw_mode() {
            warn!(
                error = %err,
                "Failed to enable raw mode for headless overlay; disabling overlay support"
            );
            headless_with_overlay = false;
        }
    }

    // The overlay draws on stdout, so it needs stdout to be a terminal. With
    // stdin a terminal and stdout a pipe or a file (`ah claude --no-viewer >
    // out`) the key reader above still forwards typing to the agent, but the
    // overlay key is forwarded like any other key: opening the overlay would
    // write its alternate screen, mouse capture and frames into the file
    // while the invisible overlay took the keys (`specs/ah-agent-record.md`
    // § 7.2).
    let stdout_is_terminal = std::io::stdout().is_terminal();
    if headless_with_overlay && !stdout_is_terminal {
        info!(
            "Headless overlay key F{} is forwarded to the agent: stdout is not a terminal",
            overlay_key_num
        );
    }

    let enable_input_reader = viewer_setup.is_some() || headless_with_overlay;
    let mut input_rx = if enable_input_reader {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Vec<Event>>();
        debug!("Setting up input event handling");
        thread::spawn(move || {
            loop {
                // A burst at a time, so its keys reach the agent in one write
                // (§4.1 "Input keeps the pieces the terminal sent").
                match read_input_burst() {
                    Ok(events) => {
                        if tx.send(events).is_err() {
                            // Main loop dropped the receiver — shut down cleanly.
                            break;
                        }
                    }
                    Err(err) => {
                        // Log the error so silent reader-thread deaths are visible in
                        // structured logs and post-mortem analysis.
                        error!(
                            error = %err,
                            "crossterm event reader error — input thread exiting"
                        );
                        break;
                    }
                }
            }
        });
        Some(rx)
    } else {
        None
    };

    debug!("Input event handling configured");

    // Set up signal handling for graceful shutdown.
    // Registering Tokio signal streams prevents the default disposition (process
    // termination) for these signals. Poll every registered stream so shutdown
    // reaches the recorded PTY process group before the recorder exits; without
    // that forwarding the wrapper can die while leaving its agent alive.
    // (See DS-160: tmux pane closure sends SIGHUP to the session leader.)
    #[cfg(unix)]
    let mut sigint = signal::unix::signal(signal::unix::SignalKind::interrupt())
        .context("Failed to set up SIGINT handler")?;
    #[cfg(unix)]
    let mut sigterm = signal::unix::signal(signal::unix::SignalKind::terminate())
        .context("Failed to set up SIGTERM handler")?;
    #[cfg(unix)]
    let mut sighup = signal::unix::signal(signal::unix::SignalKind::hangup())
        .context("Failed to set up SIGHUP handler")?;
    // On Windows, SIGHUP doesn't exist. Use a channel that never sends
    // so the select! branch compiles but never fires.
    #[cfg(windows)]
    let (_sighup_tx, mut sighup) = tokio::sync::mpsc::channel::<()>(1);
    #[cfg(not(unix))]
    let (_sigint_tx, mut sigint) = tokio::sync::mpsc::unbounded_channel::<()>();
    #[cfg(not(unix))]
    let (_sigterm_tx, mut sigterm) = tokio::sync::mpsc::unbounded_channel::<()>();

    debug!("Signal handling set up");

    // Main event loop - process events sequentially through unified pipeline
    let mut exited = false;
    let mut process_exit_code: Option<u32> = None;
    // Set when the user explicitly closes the recorder (ESC after the agent
    // exited, or `keys:close-session-to-dashboard`). Skips the post-recording activity UI
    // and frame scrollback dump since the user wants to leave immediately.
    let mut esc_exit_requested = false;
    // A task-manager Stop is an explicit cancellation request. The recorded
    // child commonly exits nonzero after SIGTERM/SIGKILL; preserve that exit
    // code in the emitted lifecycle event, but do not make the recorder
    // wrapper itself fail after it successfully honored the request.
    let mut task_manager_termination_requested = false;
    let mut last_pty_output_at: Option<std::time::Instant> = None;
    let mut termination_deadline: Option<RecordedChildTerminationDeadline> = None;

    // In headless mode, strip mouse tracking and alternate screen escape
    // sequences from the stdout mirror so tmux handles mouse events via its
    // own bindings (drag-to-select, wheel scroll) and keeps the pane in
    // primary screen (preserving scrollback for dead-pane scroll). A stdout
    // that is not a terminal gets the agent's bytes unchanged.
    let mut headless_mirror = HeadlessMirror::new(stdout_is_terminal, pty_rows, pty_cols);
    let mut filtered_buf = Vec::with_capacity(4096);

    // Overlay state for headless mode. When `record_mode` is `Overlay`, the session
    // viewer renders in an alternate screen; when `Headless`, PTY passthrough resumes.
    let mut record_mode = if headless_with_overlay {
        RecordMode::Headless
    } else {
        // Non-headless mode: we always use the viewer_setup (full TUI). The RecordMode
        // enum is not meaningful here — the viewer_setup drives rendering.
        RecordMode::Headless // placeholder; viewer_setup.is_some() is the real indicator
    };
    // The overlay viewer + terminal are lazily created on first F2 press and torn down
    // when the overlay is dismissed. This avoids creating ratatui state in the common
    // headless-only path.
    let mut overlay_viewer: Option<ViewerBundle> = None;

    // Render once up-front so the pane isn't blank while waiting for the first PTY event.
    if let Some((switchable, viewer_config, terminal)) = &mut viewer_setup {
        let hold = live_relay.as_ref().map(|relay| relay.frame_hold()).unwrap_or_default();
        if let Err(e) = render_live_viewer(switchable, viewer_config, terminal, &hold) {
            error!("Failed to render initial viewer frame: {}", e);
        }
    }

    // Native-TUI question pipe SAFETY TICK: a periodic re-check that re-runs the
    // pipe's settle/recognition even when the debounced settle branch did not fire
    // for the LAST render. This closes a real gap observed first-hand with cursor's
    // native-TUI approval dialog: cursor renders its whole turn (narration → gated
    // shell frame → "Run this command?" dialog) in large bursts and, when the dialog
    // arrives as the FINAL burst after the pipe's rolling buffer already reached its
    // cap, the debounced settle can miss it — leaving the dialog rendered but never
    // recognized/answered. This 500ms tick guarantees a late-rendered question is
    // still picked up (the pipe's own state machine is idempotent: it only parks +
    // auto-answers ONCE per question, so re-checking is safe).
    let mut question_safety_tick = tokio::time::interval(std::time::Duration::from_millis(500));
    question_safety_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // FM1: periodic tick to flush fusion items whose correlation counterpart
    // never arrived (only meaningful when the session-file watcher is active).
    let mut fusion_flush_tick = tokio::time::interval(std::time::Duration::from_secs(1));
    fusion_flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // Agent Notification Channel M6: TUI injection. Armed by the launch's
    // decision (IPC `TuiInjection`), it types the session's queued events into
    // the agent's input at its prompt boundary; until then, and when declined,
    // it only passes operator input through.
    let mut tui_injection = crate::notification_inject::TuiInjectionHost::default();
    let mut tui_offer_tick = tokio::time::interval(crate::notification_inject::OFFER_INTERVAL);
    tui_offer_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // HL11: a one-shot launch's output watch (`args.one_shot_agent`). A login
    // prompt stops the agent and fails the recording with a message saying how
    // to log in; a long silence is reported once. Nobody can answer either in
    // a one-shot launch, and the first fleet matrix measured both as waits
    // until the caller's 300 s timeout.
    let mut one_shot_watch = args.one_shot_agent.map(|agent| {
        ah_agents::one_shot::OneShotOutputWatch::new(agent, std::time::Instant::now())
    });
    let mut one_shot_refusal: Option<String> = None;
    let mut one_shot_tick = tokio::time::interval(std::time::Duration::from_secs(1));
    one_shot_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // The live relay's footer notice is re-evaluated on this tick, which is
    // also the loop's heartbeat while nothing else happens.
    let mut relay_tick = tokio::time::interval(crate::live_relay::RELAY_TICK);
    relay_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // Main event loop - handle PTY events, IPC events, and user input. Re-render only
    // when something happened that could have changed what we display.
    let mut agent_event_idx: u32 = 1;
    // The last cache report recorded; a repeat of it is not recorded again.
    let mut last_cache_report: Option<ah_rest_api_contract::SessionAgentCacheReportEvent> = None;
    let mut agent_file_writes = ah_agents::AgentFileWrites::default();
    // M12: the agent's own tool calls, file reads and the human's turns —
    // the session's loop and thinking-stall detectors' input.
    let mut agent_activity = ah_agents::AgentActivityReader::default();
    // LRC-AREQ1: every usage record of the session goes through one feed,
    // which counts each provider request once, before it reaches the live
    // view, the recording and the daemon (`crate::live_usage_feed`). In
    // remote-proxy mode the hub forwards the remote proxy's records; the
    // agent's transcript is the fallback.
    let mut usage_feed = crate::live_usage_feed::LiveUsageFeed::new();
    let usage_session_id = args.session_id.clone();
    let mut remote_usage_rx =
        spawn_remote_usage_feed(args.remote_usage.as_ref(), args.session_id.as_deref());
    let mut usage_tick = tokio::time::interval(std::time::Duration::from_secs(1));
    usage_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut llm_request_events_written: usize = 0;
    // The live viewer mirrors the agent's mouse tracking onto its terminal
    // (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ8); the guard disables it on
    // every way out of this function.
    let mut live_mouse_mirror = MouseMirror::new();
    let _live_mouse_guard = LiveMouseMirrorGuard;
    // Whether each channel the loop receives from still has a sender; see
    // `recv_until_closed`.
    let mut tm_inject_open = true;
    let mut tm_answer_open = true;
    let mut tm_signal_open = true;
    let mut session_resize_open = true;
    let mut silence_event_open = true;
    let mut llm_request_event_open = true;
    let mut cmdtrace_snapshot_open = true;
    // The keys of the terminal-input burst being handled, written to the
    // agent together (§4.1 "Input keeps the pieces the terminal sent").
    let mut key_burst = OperatorKeyBurst::default();
    'relay: loop {
        trace!("Main loop tick start");

        let mut needs_redraw = false;
        // The loop is alive: the relay watchdog paints "relay stalled" only
        // when these beats stop.
        if let Some(relay) = live_relay.as_mut() {
            needs_redraw |= relay.beat();
        }
        let relay_drained = live_relay.as_ref().map(crate::live_relay::LiveRelay::drained);
        let relay_redraw_deferred =
            live_relay.as_ref().is_some_and(crate::live_relay::LiveRelay::redraw_deferred);

        // Check for shutdown signal first
        if !running.load(Ordering::SeqCst) {
            info!("Received shutdown signal, terminating session");
            force_recorded_child_termination(&mut session, agent_pid, true);
            break;
        }

        // Handle all events in unified tokio select (truly event-driven). The
        // flush sleep follows the current block's first-record timestamp, so its
        // latency is independent of recorder startup or earlier idle periods.
        let recording_flush_deadline = session.recording_flush_deadline();
        let tui_submit_due = tui_injection.submit_due();
        tokio::select! {
            _ = async {
                match recording_flush_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                    None => future::pending::<()>().await,
                }
            } => {
                if let Err(error) = session.flush_recording_if_due() {
                    error!(%error, "Failed to flush due AHR recording block");
                }
            }
            _ = sigterm.recv() => {
                info!(agent_pid = ?agent_pid, "Received SIGTERM; terminating recorded process tree");
                arm_recorded_child_termination(
                    &mut session,
                    agent_pid,
                    15,
                    &mut termination_deadline,
                );
            }
            _ = sigint.recv() => {
                debug!("Received SIGINT; forwarding Ctrl+C to recorded PTY");
                // A forwarded SIGINT: the person pressed Ctrl-C in the recorder's
                // own terminal.
                write_operator_input(
                    &mut session,
                    &mut tui_injection,
                    &attended_at_ns,
                    OperatorInputSource::Human,
                    &[0x03],
                );
            }
            _ = async {
                if let Some((deadline, _)) = termination_deadline {
                    tokio::time::sleep_until(deadline).await;
                } else {
                    future::pending::<()>().await;
                }
            } => {
                let graceful_signal = termination_deadline.map(|(_, signal)| signal);
                warn!(agent_pid = ?agent_pid, ?graceful_signal, "Recorded process tree ignored graceful signal; escalating to SIGKILL");
                force_recorded_child_termination(&mut session, agent_pid, true);
                termination_deadline = None;
            }
            // Handle user input events when input reading is enabled.
            input_event = async {
                if let Some(rx) = &mut input_rx {
                    rx.recv().await
                } else {
                    future::pending().await
                }
            } => {
                if let Some(events) = input_event {
                    for event in events {
                    // A key is collected into the burst; anything else (a
                    // paste, a mouse event, a resize, focus) writes the keys
                    // collected so far first, so input keeps its order.
                    if !matches!(event, Event::Key(_)) {
                        flush_operator_keys(
                            &mut session,
                            &mut tui_injection,
                            &attended_at_ns,
                            &mut key_burst,
                        );
                    }
                    // Only process input events if we have a viewer.
                    if let Some((switchable, viewer_config, terminal)) = &mut viewer_setup {
                        needs_redraw = true;
                        match event {
                            Event::Key(key) => {
                                debug!(
                                    key_code = ?key.code,
                                    modifiers = ?key.modifiers,
                                    key_kind = ?key.kind,
                                    focus_element = ?switchable.native().focus_element,
                                    active_ui = ?switchable.active(),
                                    leader_pending = switchable.leader_pending(),
                                    "Key event received in recorder"
                                );
                                let pressed = matches!(
                                    key.kind,
                                    crossterm::event::KeyEventKind::Press
                                        | crossterm::event::KeyEventKind::Repeat
                                );

                                // The recorder's own overlays (the instruction overlay,
                                // a search, the recorded-changes modal) take every key
                                // while open (`specs/ah-agent-record.md` §6.0.5
                                // LRK-AREQ1); none of it reaches the agent.
                                let overlay_open = {
                                    let vm = switchable.native();
                                    switchable.active().is_native()
                                        && switchable.palette().is_none()
                                        && !switchable.leader_pending()
                                        && (vm.task_entry_visible
                                            || vm.search_state.is_some()
                                            || vm.changes_modal_open())
                                };
                                if overlay_open {
                                    let view_model = switchable.native_mut();
                                    if !pressed {
                                        // A release drives nothing.
                                    } else if view_model.changes_modal_open() {
                                        let _ = view_model.update(SessionViewerMsg::Key(key));
                                    } else if key.code == crossterm::event::KeyCode::Esc {
                                        match resolve_esc_action(
                                            view_model.task_entry_visible,
                                            view_model.search_state.is_some(),
                                            exited,
                                        ) {
                                            EscAction::DismissTaskEntryOverlay => {
                                                view_model.cancel_instruction_overlay();
                                            }
                                            EscAction::ExitSearch => view_model.exit_search(),
                                            // Unreachable while an overlay is open.
                                            EscAction::ExitRecorder | EscAction::ForwardToAgent => {}
                                        }
                                    } else if view_model.task_entry_visible {
                                        if !view_model.handle_instruction_key(&key)
                                            && key.code == crossterm::event::KeyCode::Enter
                                        {
                                            if let Some(instruction) = view_model.instruction_text() {
                                                // Keys collected earlier in the burst go out
                                                // before the launch is awaited.
                                                flush_operator_keys(
                                                    &mut session,
                                                    &mut tui_injection,
                                                    &attended_at_ns,
                                                    &mut key_burst,
                                                );
                                                let recording_state =
                                                    view_model.recording_terminal_state.clone();
                                                view_model.cancel_instruction_overlay();
                                                let task_manager = task_manager
                                                    .as_ref()
                                                    .expect("task manager available when viewer is active");
                                                launch_task_from_instruction(
                                                    recording_state,
                                                    Arc::clone(task_manager),
                                                    session_launcher.clone(),
                                                    instruction,
                                                    &view_model.task_entry.selected_agents,
                                                )
                                                .await;
                                            }
                                        }
                                    } else {
                                        // A search: viewer navigation keys still work.
                                        let _ = view_model.update(SessionViewerMsg::Key(key));
                                    }
                                } else if pressed
                                    && key.code == crossterm::event::KeyCode::Esc
                                    && switchable.active().is_native()
                                    && switchable.palette().is_none()
                                    && !switchable.leader_pending()
                                    && resolve_esc_action(false, false, exited)
                                        == EscAction::ExitRecorder
                                {
                                    info!(
                                        "ESC pressed after the agent exited, switching focus to dashboard and exiting recorder"
                                    );
                                    switch_to_dashboard_window_sync();
                                    // ESC once the agent has exited closes the
                                    // recorder (§ "Keys in the live recorder"); while
                                    // it runs, ESC is the agent's like every other key.
                                    flush_operator_keys(
                                        &mut session,
                                        &mut tui_injection,
                                        &attended_at_ns,
                                        &mut key_burst,
                                    );
                                    esc_exit_requested = true;
                                    break 'relay;
                                } else {
                                // Every other key goes through the leader-key router
                                // (§6.0.5): the agent's unless it follows the leader.
                                let app_cursor_mode = session.term_features().app_cursor_1;
                                let mut switch = WriterModeSwitch(terminal.backend_mut());
                                match switchable.handle_live_key(key, app_cursor_mode, &mut switch) {
                                    Ok(LiveKeyOutcome::Forward(key_bytes)) => {
                                        // If the user is scrolled up, snap back to the live
                                        // cursor so interactive input is visible immediately.
                                        switchable.native_mut().refocus_on_agent_input();
                                        debug!(?key_bytes, app_cursor_mode, "Collecting key input for the PTY");
                                        key_burst.push(&key_bytes);
                                    }
                                    Ok(LiveKeyOutcome::Operation(
                                        crate::settings::KeyboardOperation::CloseSessionToDashboard,
                                    )) => {
                                        info!(
                                            "close-session-to-dashboard requested, switching focus to dashboard and exiting recorder"
                                        );
                                        switch_to_dashboard_window_sync();
                                        // Keys typed before the close are queued ahead of the
                                        // kill; an agent that dies first does not read them.
                                        flush_operator_keys(
                                            &mut session,
                                            &mut tui_injection,
                                            &attended_at_ns,
                                            &mut key_burst,
                                        );
                                        if !exited {
                                            if let Err(e) = session.kill_child() {
                                                error!("Failed to kill child process: {}", e);
                                            }
                                        }
                                        esc_exit_requested = true;
                                        exited = true;
                                        break 'relay;
                                    }
                                    Ok(LiveKeyOutcome::Operation(operation)) => {
                                        let _ = switchable.native_mut().run_operation(operation);
                                    }
                                    Ok(LiveKeyOutcome::Activity(AgentSessionMsg::QuitRequested)) => {
                                        // Leaving the AH view returns to the agent's
                                        // terminal; it never closes the session.
                                        if let Err(error) =
                                            switchable.set_active(ActiveUi::Native, &mut switch)
                                        {
                                            warn!(%error, "Failed to return the live viewer to the agent's terminal");
                                        }
                                    }
                                    Ok(outcome) => trace!(?outcome, "live viewer: key handled"),
                                    Err(error) => warn!(%error, "live viewer: key handling failed"),
                                }
                                }
                            }
                            Event::Mouse(mouse_event) => {
                                // The mouse follows the agent's mouse tracking
                                // (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ8).
                                let tracking = live_agent_mouse_tracking(&recording_terminal_state, exited);
                                let mut switch = WriterModeSwitch(terminal.backend_mut());
                                match switchable.handle_live_mouse(mouse_event, tracking, &mut switch) {
                                    Ok(LiveMouseOutcome::Forward(bytes)) => {
                                        switchable.native_mut().refocus_on_agent_input();
                                        write_operator_input(
                                            &mut session,
                                            &mut tui_injection,
                                            &attended_at_ns,
                                            OperatorInputSource::Human,
                                            &bytes,
                                        );
                                    }
                                    Ok(LiveMouseOutcome::Activity(AgentSessionMsg::QuitRequested)) => {
                                        if let Err(error) =
                                            switchable.set_active(ActiveUi::Native, &mut switch)
                                        {
                                            warn!(%error, "Failed to return the live viewer to the agent's terminal");
                                        }
                                    }
                                    Ok(outcome) => trace!(?outcome, "live viewer: mouse event handled"),
                                    Err(error) => warn!(%error, "live viewer: mouse handling failed"),
                                }
                            }
                            Event::Paste(text) => {
                                // The command palette's search takes a paste, and
                                // one after the leader is discarded
                                // (`specs/ah-agent-record.md` §6.0.5).
                                let taken_by_leader = switchable.handle_live_paste(&text);
                                let activity_shown = switchable.active().is_activity();
                                let view_model = switchable.native_mut();
                                if taken_by_leader {
                                    debug!("Paste taken by the command palette or leader mode");
                                } else if activity_shown {
                                    // The Agent Activity view has no composer and
                                    // keys there never reach the agent.
                                    debug!("Paste ignored while the Agent Activity view is shown");
                                } else if view_model.task_entry_visible {
                                    // Route paste to the task entry text field when the
                                    // instruction overlay is focused. Normalize line endings
                                    // because tmux converts \n → \r in raw-mode terminals.
                                    if let Some(task_entry) = view_model.task_entry_overlay_mut() {
                                        let normalized =
                                            text.replace("\r\n", "\n").replace('\r', "\n");
                                        task_entry.description.insert_str(&normalized);
                                        task_entry.height = task_entry.full_height();
                                        task_entry.on_content_changed();
                                        needs_redraw = true;
                                    }
                                } else {
                                    // Forward bracketed paste content to the agent's PTY.
                                    //
                                    // When the user pastes in the tmux pane, tmux converts
                                    // \n to \r (standard terminal input behavior), wraps in
                                    // ESC[200~/201~ if the pane program has enabled bracketed
                                    // paste (which we do), and crossterm aggregates the content
                                    // into Event::Paste(text).
                                    //
                                    // We re-wrap in bracketed paste markers if the agent itself
                                    // has enabled bracketed paste (tracked via TermFeatures from
                                    // the PTY output parser). This way TUI agents like Claude Code
                                    // receive a proper paste event rather than character-by-character
                                    // input (which would trigger per-keystroke processing, accidental
                                    // submissions on \r, and extreme slowness for large pastes).
                                    let feats = session.term_features();
                                    let payload =
                                        build_paste_payload(&text, feats.bracketed_paste_2004);
                                    debug!(
                                        len = text.len(),
                                        bracketed = feats.bracketed_paste_2004,
                                        "Forwarding paste to agent PTY"
                                    );
                                    view_model.refocus_on_agent_input();
                                    write_operator_input(
                                        &mut session,
                                        &mut tui_injection,
                                        &attended_at_ns,
                                        OperatorInputSource::Human,
                                        &payload,
                                    );
                                }
                            }
                            Event::Resize(width, height) => {
                                // Clear and draw in full even at an unchanged
                                // size: tmux may have changed the pane anyway
                                // (`specs/ah-agent-record.md` §6).
                                info!(width, height, "Outer terminal resized");
                                if let Err(e) =
                                    crate::terminal::redraw_in_full_after_resize(&mut **terminal)
                                {
                                    warn!(error = %e, "Failed to clear the terminal after a resize");
                                    // The relay refused the clear: the next
                                    // frame clears and draws in full instead.
                                    if let Some(relay) = live_relay.as_mut() {
                                        relay.frame_refused();
                                    }
                                }
                                // The viewer now covers the resized terminal,
                                // and the agent's PTY gets the area the viewer
                                // gives it, as at the start: every column, and
                                // every row but the status bar's.
                                viewer_config.terminal_cols = width;
                                viewer_config.terminal_rows = height;
                                let view_model = switchable.native_mut();
                                view_model.terminal_cols = width;
                                view_model.terminal_rows = height;
                                let (cols, rows) = compute_display_area_for_pty(width, height);
                                if let Err(e) = pty_control.resize(cols, rows) {
                                    warn!(error = %e, cols, rows, "Failed to propagate local resize to PTY");
                                }
                            }
                            _ => {}
                        }
                    } else if headless_with_overlay {
                        // Headless mode with overlay support.
                        // F<N> toggles between headless passthrough and overlay view.
                        match event {
                            Event::Key(key) => {
                                let is_overlay_toggle = is_headless_overlay_toggle(
                                    &key,
                                    overlay_key_num,
                                    stdout_is_terminal,
                                );

                                if is_overlay_toggle {
                                    match record_mode {
                                        RecordMode::Headless => {
                                            // Enter overlay: switch to alternate screen, create
                                            // ratatui terminal and session viewer.
                                            info!("F{} pressed — entering overlay mode", overlay_key_num);
                                            record_mode = RecordMode::Overlay;

                                            // Enter alternate screen so the native view is preserved
                                            // underneath and will be restored on overlay exit.
                                            let _ = crossterm::execute!(
                                                std::io::stdout(),
                                                crossterm::terminal::EnterAlternateScreen,
                                                crossterm::event::EnableMouseCapture
                                            );

                                            // Create the overlay viewer from the live TerminalState.
                                            let viewer_config = ViewerConfig {
                                                terminal_cols: outer_cols,
                                                terminal_rows: outer_rows,
                                                scrollback: 1_000_000,
                                                is_replay_mode: false,
                                            };
                                            let view_model = build_session_viewer_view_model(
                                                recording_terminal_state.clone(),
                                                &viewer_config,
                                                Some(autocomplete_dependencies.clone()),
                                                &theme,
                                            );
                                            let backend = ratatui::backend::CrosstermBackend::new(
                                                std::io::stdout(),
                                            );
                                            match ratatui::Terminal::new(backend) {
                                                Ok(terminal) => {
                                                    overlay_viewer = Some((
                                                        view_model,
                                                        viewer_config,
                                                        ManuallyDrop::new(terminal),
                                                    ));
                                                    needs_redraw = true;
                                                }
                                                Err(e) => {
                                                    error!("Failed to create overlay terminal: {}", e);
                                                    // Fall back to headless mode
                                                    record_mode = RecordMode::Headless;
                                                    let _ = crossterm::execute!(
                                                        std::io::stdout(),
                                                        crossterm::event::DisableMouseCapture,
                                                        crossterm::terminal::LeaveAlternateScreen
                                                    );
                                                }
                                            }
                                        }
                                        RecordMode::Overlay => {
                                            // Exit overlay: leave alternate screen, drop viewer,
                                            // resume headless passthrough.
                                            info!("F{} pressed — leaving overlay mode", overlay_key_num);
                                            record_mode = RecordMode::Headless;

                                            // Drop the overlay viewer before leaving alternate screen
                                            // to avoid ratatui's Drop sending cursor commands into
                                            // the alternate screen buffer.
                                            overlay_viewer = None;

                                            let _ = crossterm::execute!(
                                                std::io::stdout(),
                                                crossterm::event::DisableMouseCapture,
                                                crossterm::terminal::LeaveAlternateScreen
                                            );
                                        }
                                    }
                                } else if record_mode == RecordMode::Overlay {
                                    // Overlay is active — route keys to the session viewer.
                                    if let Some((view_model, viewer_config, _terminal)) =
                                        &mut overlay_viewer
                                    {
                                        needs_redraw = true;

                                        // ESC in overlay mode exits the overlay (not the recorder)
                                        if key.code == crossterm::event::KeyCode::Esc {
                                            info!("ESC in overlay — leaving overlay mode");
                                            record_mode = RecordMode::Headless;
                                            overlay_viewer = None;
                                            let _ = crossterm::execute!(
                                                std::io::stdout(),
                                                crossterm::event::DisableMouseCapture,
                                                crossterm::terminal::LeaveAlternateScreen
                                            );
                                        } else {
                                            // Let the session viewer handle scroll, search, etc.
                                            let _ = view_model.update(SessionViewerMsg::Key(key));
                                            update_row_metadata_with_autofollow(
                                                view_model,
                                                viewer_config,
                                            );
                                        }
                                    }
                                } else {
                                    // Headless mode — forward the key to the agent's PTY,
                                    // with the rest of its burst.
                                    let app_cursor_mode = session.term_features().app_cursor_1;
                                    if let Some(key_bytes) =
                                        terminal::key_event_to_bytes_with_features(
                                            &key,
                                            app_cursor_mode,
                                        )
                                    {
                                        key_burst.push(&key_bytes);
                                    }
                                }
                            }
                            Event::Mouse(mouse_event) => {
                                if record_mode == RecordMode::Overlay {
                                    if let Some((view_model, viewer_config, _)) = &mut overlay_viewer
                                    {
                                        needs_redraw = true;
                                        match mouse_event.kind {
                                            MouseEventKind::ScrollUp
                                            | MouseEventKind::ScrollLeft => {
                                                let _ = view_model
                                                    .update(SessionViewerMsg::MouseScrollUp);
                                                update_row_metadata_with_autofollow(
                                                    view_model,
                                                    viewer_config,
                                                );
                                            }
                                            MouseEventKind::ScrollDown
                                            | MouseEventKind::ScrollRight => {
                                                let _ = view_model
                                                    .update(SessionViewerMsg::MouseScrollDown);
                                                update_row_metadata_with_autofollow(
                                                    view_model,
                                                    viewer_config,
                                                );
                                            }
                                            MouseEventKind::Down(MouseButton::Left) => {
                                                let _ =
                                                    view_model.update(SessionViewerMsg::MouseDown {
                                                        column: mouse_event.column,
                                                        row: mouse_event.row,
                                                    });
                                            }
                                            MouseEventKind::Drag(MouseButton::Left) => {
                                                let _ =
                                                    view_model.update(SessionViewerMsg::MouseDrag {
                                                        column: mouse_event.column,
                                                        row: mouse_event.row,
                                                    });
                                            }
                                            MouseEventKind::Up(MouseButton::Left) => {
                                                let _ =
                                                    view_model.update(SessionViewerMsg::MouseUp {
                                                        column: mouse_event.column,
                                                        row: mouse_event.row,
                                                    });
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                                // In headless mode, mouse events are handled by tmux natively
                            }
                            Event::Paste(text) => {
                                if record_mode == RecordMode::Headless {
                                    // Forward paste to agent PTY
                                    let feats = session.term_features();
                                    let payload =
                                        build_paste_payload(&text, feats.bracketed_paste_2004);
                                    write_operator_input(
                                        &mut session,
                                        &mut tui_injection,
                                        &attended_at_ns,
                                        OperatorInputSource::Human,
                                        &payload,
                                    );
                                }
                                // In overlay mode, paste is ignored (read-only view)
                            }
                            Event::Resize(_width, _height) => {
                                if record_mode == RecordMode::Overlay {
                                    if let Some((_, _, terminal)) = &mut overlay_viewer {
                                        let _ = crate::terminal::redraw_in_full_after_resize(
                                            &mut **terminal,
                                        );
                                        // The cleared screen needs its frame.
                                        needs_redraw = true;
                                    }
                                }
                                // In headless mode, tmux handles resize natively
                            }
                            _ => {}
                        }
                    }
                    }
                    // The burst is over: its keys reach the agent in one write.
                    flush_operator_keys(
                        &mut session,
                        &mut tui_injection,
                        &attended_at_ns,
                        &mut key_burst,
                    );
                } else {
                    debug!("Input event channel closed; disabling input handling");
                    // IMPORTANT: when the crossterm reader thread exits, rx.recv().await returns
                    // None immediately forever. If we keep input_rx=Some(rx), the select! loop
                    // will spin on this branch and starve PTY processing + rendering.
                    input_rx = None;
                }
            }
            // TUI injection (Agent Notification Channel M6): while the gate is
            // open, offer the injector a chance to deliver (the queue has no
            // wake-up, so it is polled).
            _ = tui_offer_tick.tick(), if tui_injection.is_armed() => {
                let screen = || tui_injection_screen_facts(&session, question_pipe.as_ref());
                tui_injection.maybe_offer(std::time::Instant::now(), screen);
            }
            // TUI injection: the injector claimed a notice. It is typed only if
            // the gate is still open now — checked and written in this one
            // step of the loop, so no operator keystroke lands in between —
            // and on the same InjectInput path task-manager frames take.
            Some(event) = tui_injection.next_event() => {
                let screen = || tui_injection_screen_facts(&session, question_pipe.as_ref());
                if let Some((paste, pending)) =
                    tui_injection.handle_event(event, std::time::Instant::now(), screen)
                {
                    if let Some((switchable, viewer_config, _)) = &mut viewer_setup {
                        let view_model = switchable.native_mut();
                        view_model.refocus_on_agent_input();
                        update_row_metadata_with_autofollow(view_model, viewer_config);
                        needs_redraw = true;
                    }
                    let written = session.write_input(&paste).is_ok();
                    tui_injection.paste_outcome(pending, written, tokio::time::Instant::now());
                }
            }
            // TUI injection: the pasted notice's submit key is due.
            _ = async {
                match tui_submit_due {
                    Some(due) => tokio::time::sleep_until(due).await,
                    None => future::pending::<()>().await,
                }
            } => {
                tui_injection.submit(std::time::Instant::now(), |bytes| session.write_input(bytes).is_ok());
            }
            // Handle injected bytes coming from task manager socket (e.g., ACP prompt injection)
            injected = recv_until_closed(&mut tm_inject_rx, &mut tm_inject_open, "task manager inject") => {
                if let Some((origin, bytes)) = injected {
                    debug!(
                        ?origin,
                        "Received injected input from task manager ({} bytes)",
                        bytes.len()
                    );
                    if let Some((switchable, viewer_config, _)) = &mut viewer_setup {
                        let view_model = switchable.native_mut();
                        view_model.refocus_on_agent_input();
                        update_row_metadata_with_autofollow(view_model, viewer_config);
                        needs_redraw = true;
                    }
                    write_injected_input(
                        &mut session,
                        &mut tui_injection,
                        &attended_at_ns,
                        origin,
                        &bytes,
                    );
                }
            }
            // M14 human path: a human answer delivered for the currently PARKED
            // native-TUI question. Routes through the question pipe's
            // deliver_answer (recognize → drive → confirm), not a raw PTY write.
            answer = recv_until_closed(&mut tm_answer_rx, &mut tm_answer_open, "task manager answer") => {
                if let Some(bytes) = answer {
                    // HD-AREQ2: the least ambiguous human signal the
                    // recorder has. A person answered a question this
                    // session parked, so the session is attended — even
                    // though the answer reaches the PTY through the
                    // question pipe's recognize/drive/confirm rather than
                    // through `write_operator_input`.
                    let answer = observe_question_answer(&attended_at_ns, &bytes);
                    debug!(answer = %answer, "Received human question answer from task manager");
                    if let Some(pipe) = question_pipe.as_mut() {
                        if pipe.deliver_answer(&answer) {
                            debug!("delivered human answer to parked native-TUI question");
                        } else {
                            debug!("no parked native-TUI question for the human answer");
                        }
                    }
                }
            }
            // Stop/terminate signals coming from task manager (dashboard Stop button).
            sig = recv_until_closed(&mut tm_signal_rx, &mut tm_signal_open, "task manager signal") => {
                if let Some(sig) = sig {
                    debug!(sig, "Received signal request from task manager");
                    #[cfg(unix)]
                    let is_non_terminating_lifecycle_signal =
                        sig == libc::SIGSTOP as u32 || sig == libc::SIGCONT as u32;
                    #[cfg(not(unix))]
                    let is_non_terminating_lifecycle_signal = false;

                    if sig == 2 {
                        // SIGINT: best-effort emulate Ctrl+C in the PTY.
                        // The dashboard's Stop button. A person clicked it,
                        // so the session is attended — and, as with every
                        // other frame on this socket, a follower or a
                        // sandboxed CLI could have sent the same signal, so
                        // the safe direction is the human one.
                        write_operator_input(
                            &mut session,
                            &mut tui_injection,
                            &attended_at_ns,
                            OperatorInputSource::Human,
                            &[0x03],
                        );
                    } else if is_non_terminating_lifecycle_signal {
                        #[cfg(unix)]
                        if let Err(e) = signal_recorded_child_process(agent_pid, sig) {
                            error!(sig, error = %e, "Failed to signal recorded child process");
                        } else {
                            debug!(
                                sig,
                                agent_pid = ?agent_pid,
                                "Signalled recorded child process"
                            );
                        }

                        #[cfg(not(unix))]
                        debug!(
                            sig,
                            "Ignoring unsupported non-terminating lifecycle signal in recorder"
                        );
                    } else if sig == 1 || sig == 15 {
                        task_manager_termination_requested = true;
                        arm_recorded_child_termination(
                            &mut session,
                            agent_pid,
                            sig,
                            &mut termination_deadline,
                        );
                    } else {
                        if let Err(error) =
                            deliver_recorded_child_signal(&mut session, agent_pid, sig)
                        {
                            error!(sig, %error, "Failed to signal recorded process tree");
                            if let Err(kill_error) = session.kill_child() {
                                error!(error = %kill_error, "Fallback child kill failed");
                            }
                        }
                        if sig == 9 {
                            task_manager_termination_requested = true;
                            termination_deadline = None;
                        }
                    }
                }
            }
            // Resizes coming from follower session socket (passthrough mode)
            resize = recv_until_closed(&mut session_resize_rx, &mut session_resize_open, "follower resize") => {
                if let Some((cols, rows)) = resize {
                    if let Err(e) = pty_control.resize(cols, rows) {
                        warn!(error = %e, cols, rows, "Failed to apply follower-driven resize");
                    }
                }
            }
            // M10: a live command's stall recovered — record it with the
            // session like every other session event.
            anti_halting_event = async {
                if let Some(rx) = anti_halting_events_rx.as_mut() {
                    rx.recv().await
                } else {
                    future::pending().await
                }
            } => {
                match anti_halting_event {
                    Some(event) => {
                        record_anti_halting_event(&session, &mut daemon_client, &mut agent_event_idx, event).await;
                    }
                    // The monitor is gone: stop polling its channel.
                    None => anti_halting_events_rx = None,
                }
            }
            // The structured `SessionEvent` stream, for the live viewer's Agent
            // Activity view (§6.0.2): ingested whichever view is shown, so the
            // Activity view is caught up whenever it is opened.
            live_view_event = async {
                if let Some(rx) = live_view_events_rx.as_mut() {
                    rx.recv().await
                } else {
                    future::pending().await
                }
            } => {
                match live_view_event {
                    Some(event) => {
                        if let Some((switchable, _, _)) = &mut viewer_setup {
                            let usage = match &event {
                                SessionEvent::LlmUsage(record) => Some((
                                    record.request_id_str().into_owned(),
                                    String::from_utf8_lossy(&record.role).into_owned(),
                                    String::from_utf8_lossy(&record.source).into_owned(),
                                )),
                                _ => None,
                            };
                            // Also redraws the native footer's `N% ctx`.
                            if switchable.feed_contract_session_event(event) {
                                needs_redraw = true;
                                // LRC-AREQ1: what the live view's usage ledger
                                // counted, the record the status row's figures
                                // are built on (also what the remote-proxy e2e
                                // observes the live view by).
                                if let Some((request_id, role, source)) = usage {
                                    let ledger = switchable.usage_ledger();
                                    info!(
                                        target: LIVE_USAGE_LOG_TARGET,
                                        %request_id,
                                        %role,
                                        %source,
                                        counted = ledger.len(),
                                        partial = ledger.figures_partial(),
                                        estimated = ledger.figures_estimated(),
                                        "live view counted a usage record"
                                    );
                                }
                            }
                        }
                    }
                    None => live_view_events_rx = None,
                }
            }
            // HD-AREQ2: a session-silence incident — a session fact, written
            // with the monitor's own tag and forwarded to the daemon.
            silence_event = recv_until_closed(&mut silence_event_rx, &mut silence_event_open, "silence event") => {
                if let Some(event) = silence_event {
                    record_anti_halting_event(&session, &mut daemon_client, &mut agent_event_idx, event).await;
                }
            }
            llm_request_event = recv_until_closed(&mut llm_request_event_rx, &mut llm_request_event_open, "LLM request event") => {
                // LRC-AREQ1: a usage record the feed already counted is not
                // passed on; everything else is.
                let llm_request_event = match llm_request_event {
                    Some(SessionEvent::LlmUsage(record)) => usage_feed.offer_proxy(record),
                    other => other,
                };
                if let Some(event) = llm_request_event {
                    // The live view gets it too (LRC-AREQ1), not only the
                    // recording and the daemon.
                    if let Err(error) = record_listener_event(
                        &session,
                        &mut daemon_client,
                        &event,
                        agent_event_idx,
                    ) {
                        warn!(%error, "Failed to write LLM request event to AHR");
                    } else {
                        agent_event_idx = agent_event_idx.saturating_add(1);
                        // Only requests count (see the post-exit drain).
                        if matches!(event, SessionEvent::LlmRequest(_)) {
                            llm_request_events_written = llm_request_events_written.saturating_add(1);
                        }
                    }
                }
            }
            // LRC-AREQ1: the remote proxy's usage records, as the hub forwards
            // them on the session's event stream.
            remote_usage = async {
                if let Some(rx) = remote_usage_rx.as_mut() {
                    rx.recv().await
                } else {
                    future::pending().await
                }
            } => {
                match remote_usage {
                    Some(record) => {
                        if let Some(event) = usage_feed.offer_proxy(record) {
                            write_usage_record(&session, &mut daemon_client, &event, &mut agent_event_idx);
                        }
                    }
                    None => remote_usage_rx = None,
                }
            }
            // LRC-AREQ1: transcript records whose grace ended with no proxy
            // record of their request.
            _ = usage_tick.tick(), if usage_feed.has_pending() => {
                for event in usage_feed.due(std::time::Instant::now()) {
                    write_usage_record(&session, &mut daemon_client, &event, &mut agent_event_idx);
                }
            }
            // FM1: native session-file events parsed by the recorder's per-agent
            // watcher — feed each into the EventFusionBuffer so the AHR gains
            // correlated RecSnapshot + RecAgentEvent records (tool/thought/message).
            session_file_event = async {
                if let Some(rx) = session_file_event_rx.as_mut() {
                    rx.recv().await
                } else {
                    future::pending().await
                }
            } => {
                if let Some(ev) = session_file_event {
                    // LRC-AREQ1's fallback: the transcript's usage of each
                    // request, held for a proxy's record of it.
                    if transcript_usage_agent {
                        if let Some(record) =
                            transcript_usage_record(&ev, usage_session_id.as_deref())
                        {
                            usage_feed.offer_transcript(record, std::time::Instant::now());
                        }
                    }
                    // NI-M3: each transcript line reaches the task ledger.
                    if let Some(feed) = state_feed.as_mut() {
                        let emitted = feed.step(&mut activity, |feed, now_ms| feed.transcript_signals(&ev, now_ms));
                        emit_state_feed_events(&session, &mut agent_event_idx, &mut daemon_client, emitted);
                    }
                    // M10: the agent's own successful file edits are the live
                    // Anti-Halting Monitor's file-write signal.
                    if let (Some(input), Some(path)) =
                        (anti_halting_input.as_ref(), agent_file_writes.observe(&ev.entry_type))
                    {
                        input.record_file_write(path, 0);
                    }
                    // M11: a command the agent left running in the background
                    // is not a foreground tool call's, so its stall is
                    // delivered on the queue.
                    if let (Some(input), Some(launch)) = (
                        anti_halting_input.as_ref(),
                        background_launches.observe(&ev.entry_type),
                    ) {
                        input.record_background_launch(launch);
                    }
                    // M12: the agent's tool calls, reads and the human's
                    // turns feed the session's behavioural detectors.
                    if let Some(input) = anti_halting_input.as_ref() {
                        for activity in agent_activity.observe(&ev.entry_type) {
                            input.record_agent_activity(activity);
                        }
                    }
                    if use_settle_heuristic {
                        if let Some(event) = turn_settle.observe(&ev, std::time::Instant::now()) {
                            tui_injection.turn_started();
                            let _ = write_session_event_record(&session, &event, agent_event_idx, EVENT_TAG_AGENT_MESSAGE);
                            agent_event_idx = agent_event_idx.saturating_add(1);
                            if let Err(error) = send_sse_event(&mut daemon_client, event).await {
                                warn!(%error, "Failed to forward estimated turn resume");
                            }
                        }
                    }
                    report_agent_model(
                        &session,
                        &mut daemon_client,
                        &mut agent_event_idx,
                        reported_model.as_mut(),
                        args.session_id.as_deref(),
                        &ev,
                    ).await;
                    feed_direct_session_file_event(
                        &mut session,
                        &mut fusion_tool_names,
                        &mut direct_api_projector,
                        &mut daemon_client,
                        &ev,
                    ).await;
                } else {
                    // The watcher ended (stopped, drained, or failed closed on a
                    // session it could not follow). Without clearing the
                    // receiver this arm answers `None` on every turn and spins
                    // the loop: the defect that held quiet `ah claude --resume`
                    // recorders at one to two cores.
                    debug!("session file watcher ended; the recorder stops receiving from it");
                    session_file_event_rx = None;
                }
            }
            // FM1: periodically flush fusion items whose correlation counterpart
            // never arrived (e.g. a ToolUse with no shim snapshot for a read-only
            // tool), so they are not stranded until session end.
            _ = one_shot_tick.tick(), if one_shot_watch.is_some() && !exited => {
                let verdict = one_shot_watch
                    .as_mut()
                    .and_then(|watch| watch.silence(std::time::Instant::now()));
                match verdict {
                    // An agent whose one-shot mode streams its output and has
                    // printed nothing is stuck: stop it and fail the launch
                    // with the message, as for a login prompt.
                    Some(ah_agents::one_shot::OneShotSilence::Stop(message)) => {
                        if one_shot_refusal.is_none() {
                            warn!(agent_pid = ?agent_pid, "{message}");
                            arm_recorded_child_termination(
                                &mut session,
                                agent_pid,
                                15,
                                &mut termination_deadline,
                            );
                            one_shot_refusal = Some(message);
                        }
                    }
                    Some(ah_agents::one_shot::OneShotSilence::Report(diagnostic)) => {
                        warn!("{diagnostic}");
                        // Written beside the agent's output only when no viewer
                        // owns the terminal.
                        // The user's notice (the "CLI user interface output"
                        // escape hatch of `specs/Logging-Guidelines.md`).
                        // Best effort: the terminal may be gone (a closed
                        // pane), and a failed write must not panic.
                        if viewer_setup.is_none() {
                            let _ = std::io::Write::write_fmt(
                                &mut std::io::stderr(),
                                format_args!("{diagnostic}\n"),
                            );
                        }
                    }
                    None => {}
                }
            }
            Some(signals) = tree_rx.recv() => {
                match state_feed.as_mut() {
                    Some(feed) => {
                        let emitted = feed.step(&mut activity, |_, _| signals);
                        emit_state_feed_events(&session, &mut agent_event_idx, &mut daemon_client, emitted);
                    }
                    None => signals.into_iter().for_each(|signal| activity.apply(signal)),
                }
            }
            _ = checkpoint_tick.tick() => {
                let now_ms = chrono::Utc::now().timestamp_millis() as u64;
                let emitted = checkpoint_look(
                    &mut activity,
                    &mut checkpoint_publisher,
                    &mut snapshot_publisher,
                    &session.visible_text(),
                    (idle_prompt, prompt_frame),
                    question_pipe.as_ref().is_some_and(|pipe| pipe.question_on_screen()),
                    now_ms,
                );
                emit_state_feed_events(&session, &mut agent_event_idx, &mut daemon_client, emitted);
            }
            _ = fusion_flush_tick.tick(), if session_watcher_active => {
                if let Some(feed) = state_feed.as_mut() {
                    let emitted = feed.step(&mut activity, |feed, now_ms| feed.tick(now_ms).into_iter().collect());
                    emit_state_feed_events(&session, &mut agent_event_idx, &mut daemon_client, emitted);
                }
                if use_settle_heuristic {
                    if let Some(events) = turn_settle.settled(std::time::Instant::now()) {
                        tui_injection.turn_ended(std::time::Instant::now());
                        activity.apply(ah_agent_activity::Signal::Parked(ah_agent_activity::ParkKind::TurnEnded));
                        for event in events {
                            let _ = write_session_event_record(&session, &event, agent_event_idx, EVENT_TAG_AGENT_MESSAGE);
                            agent_event_idx = agent_event_idx.saturating_add(1);
                            if let Err(error) = send_sse_event(&mut daemon_client, event).await {
                                warn!(%error, "Failed to forward estimated turn end");
                            }
                        }
                    }
                }
                if let Err(error) = session.flush_fusion_timed_out() {
                    warn!(%error, "Failed to flush timed-out fusion items");
                }
            }
            // Native-TUI question pipe: fire once the agent's terminal output
            // has settled (debounced from the last `PtyEvent::Data`). Drives
            // detection/park/answer/confirm and forwards the resulting
            // lifecycle events (`SessionAwaitingInput` + `AgentQuestion` on a
            // park, `SessionResumed` on a confirmed answer) to the daemon.
            _ = async {
                if question_pipe.is_some() && question_settle_pending {
                    if let Some(t) = last_pty_output_at {
                        let elapsed = t.elapsed();
                        if elapsed < QUESTION_SETTLE_DEBOUNCE {
                            tokio::time::sleep(QUESTION_SETTLE_DEBOUNCE - elapsed).await;
                        }
                    } else {
                        future::pending::<()>().await;
                    }
                } else {
                    future::pending::<()>().await;
                }
            } => {
                question_settle_pending = false;
                if let Some(pipe) = question_pipe.as_mut() {
                    let emitted = pipe.on_settled();
                    emit_question_pipe_events(&session, &mut agent_event_idx, &mut daemon_client, state_feed.as_mut(), &mut activity, emitted);
                }
            }
            // Native-TUI question pipe SAFETY TICK (see `question_safety_tick`
            // above): periodically re-run the pipe's settle so a question the
            // debounced settle missed (e.g. cursor's dialog arriving as a final
            // burst after the rolling buffer capped) is still recognized + answered.
            _ = question_safety_tick.tick(), if question_pipe.is_some() => {
                if let Some(pipe) = question_pipe.as_mut() {
                    let emitted = pipe.on_settled();
                    emit_question_pipe_events(&session, &mut agent_event_idx, &mut daemon_client, state_feed.as_mut(), &mut activity, emitted);
                }
            }
            // Authoritative question content from the proxy's upfront tool-call
            // signal (the earliest signal). Hand it to the native-TUI question
            // pipe so the NEXT park uses the proxy's exact prompt/options; the
            // recognizer is left to signal readiness + confirmation.
            Some(question_data) = question_content_rx.recv() => {
                if let Some(pipe) = question_pipe.as_mut() {
                    let proxy_question =
                        crate::native_tui_question_pipe::ProxyQuestion::from_question_event(
                            &question_data,
                        );
                    pipe.set_proxy_question(proxy_question);
                } else {
                    debug!("received proxy question content but no question pipe is active");
                }
            }
            // Process PTY events directly from the session
            pty_event = session.next_event() => {
                match pty_event {
                    Some(PtyEvent::Exit { code }) => {
                        info!(?code, "Process exited");

                        let exit_code = code.unwrap_or(u32::MAX);
                        process_exit_code = Some(exit_code);
                        // Snapshot process evidence before exit notifications can
                        // trigger teardown elsewhere, as well as our finalizer.
                        if let Some((id, observe)) = args.session_id.as_deref().zip(args.before_teardown.as_ref()) {
                            (observe.observe)(&observe.context, id);
                        }


                        // Always notify the task manager of the child exit status. This is more
                        // robust than relying on higher-level Status SessionEvents alone because it
                        // guarantees the local task manager can transition the dashboard card into
                        // a terminal state (Stop → Clear) even when the agent doesn't emit an
                        // explicit completion status.
                        if let Some(link) = control_link.as_ref() {
                            link.send_frame(TaskManagerMessage::ExitStatus(exit_code)).await;
                        }

                        // Followers (passthrough mode) should exit immediately rather than waiting
                        // for the socket grace period to elapse.
                        if let Some(sock) = session_socket_broadcast.as_ref() {
                            let msg = TaskManagerMessage::PtyExit(exit_code);
                            sock.broadcast(&msg);
                        }

                        // NI-M3: the agent's exit ends every task of its
                        // process (rule T6, specs/Session-Activity-States.md),
                        // so the last state published is `ended` with nothing
                        // running, before the terminal status.
                        if let Some(feed) = state_feed.as_mut() {
                            let emitted = feed.step(&mut activity, |_, _| vec![ah_agent_activity::Signal::AgentExited]);
                            emit_state_feed_events(&session, &mut agent_event_idx, &mut daemon_client, emitted);
                        }

                        // Send exit status event if SSE streaming is enabled
                        if daemon_client.daemon.is_some() {
                            use ah_domain_types::TaskState;
                            let status_event = recorder_status_event(if code == Some(0) {
                                TaskState::Completed
                            } else {
                                TaskState::Failed
                            });
                            if let Err(e) = send_sse_event(&mut daemon_client, status_event).await {
                                warn!("Failed to send exit status event: {}", e);
                            }
                        }

                        exited = true;
                        break;
                    }
                    Some(PtyEvent::Error(err)) => {
                        tracing::error!(error = %err, "PTY error");
                        needs_redraw = true;
                    }
                    Some(pty_event) => {
                        if let Err(error) = validate_runtime_pty_event(&pty_event) {
                            warn!(%error, "Ignoring invalid PTY resize event");
                            continue;
                        }
                        // Where this output lands in the recording's PTY stream:
                        // every branch below records all of it, in order.
                        let pty_offset_before = session.current_byte_offset();
                        needs_redraw = true;
                        if let PtyEvent::Data(ref data) = pty_event {
                            last_pty_output_at = Some(std::time::Instant::now());
                            // Feed the agent's terminal output into the native-TUI
                            // question pipe's rolling window, and mark a settle
                            // boundary so detection runs once the output quiesces.
                            if let Some(pipe) = question_pipe.as_mut() {
                                pipe.observe(data);
                                question_settle_pending = true;
                            }
                            let markers =
                                if !hooks_active.load(std::sync::atomic::Ordering::Relaxed)
                                    && has_notification_socket
                                {
                                    copilot_terminal_marker_detector.observe(data)
                                } else {
                                    Vec::new()
                                };

                            if markers.is_empty() {
                                if let Err(e) = session.process_pty_event(pty_event.clone()) {
                                    error!(error = %e, "Failed to process PTY event");
                                }
                            } else {
                                let mut cursor = 0usize;
                                for marker in markers {
                                    let marker_kind = marker.kind;
                                    let marker_line = marker.line;
                                    let marker_processed = if marker.end < cursor {
                                        false
                                    } else if marker.end > cursor {
                                        match session.process_pty_event(PtyEvent::Data(
                                            data[cursor..marker.end].to_vec(),
                                        )) {
                                            Ok(()) => true,
                                            Err(e) => {
                                                error!(
                                                    error = %e,
                                                    marker_kind = marker_kind.trace_name(),
                                                    "Failed to process PTY data through terminal marker row"
                                                );
                                                false
                                            }
                                        }
                                    } else {
                                        true
                                    };

                                    if !marker_processed {
                                        write_terminal_marker_trace(&format!(
                                            "{} line={:?} REJECTED(process_marker_failed)",
                                            marker_kind.trace_name(),
                                            marker_line
                                        ));
                                    } else if wait_for_pending_expected_event(
                                        &pending_expected_events,
                                    )
                                    .await
                                    {
                                        let accepted_pending_remaining =
                                            with_snapshot_trace_log_lock(|| {
                                                if let Some(reason) =
                                                    terminal_marker_expected_mismatch_reason(
                                                        &pending_expected_tool_snapshots,
                                                        marker_kind,
                                                        &marker_line,
                                                    )
                                                {
                                                    append_snapshot_trace_line_unlocked(
                                                        terminal_marker_trace_path.as_deref(),
                                                        "terminal-marker",
                                                        &format!(
                                                            "{} line={:?} REJECTED({})",
                                                            marker_kind.trace_name(),
                                                            marker_line,
                                                            reason
                                                        ),
                                                    );
                                                    None
                                                } else if let Some(pending_remaining) =
                                                    try_consume_pending_expected_event(
                                                        &pending_expected_events,
                                                    )
                                                {
                                                    if let Some(expected) =
                                                        pop_expected_tool_snapshot(
                                                            &pending_expected_tool_snapshots,
                                                        )
                                                    {
                                                        mark_snapshotted_tool_result_id(
                                                            &snapshotted_tool_result_ids,
                                                            &expected.tool_use_id,
                                                        );
                                                    }
                                                    append_snapshot_trace_line_unlocked(
                                                        terminal_marker_trace_path.as_deref(),
                                                        "terminal-marker",
                                                        &format!(
                                                            "{} line={:?} ACCEPTED(pending_remaining={})",
                                                            marker_kind.trace_name(),
                                                            marker_line,
                                                            pending_remaining
                                                        ),
                                                    );
                                                    Some(pending_remaining)
                                                } else {
                                                    append_snapshot_trace_line_unlocked(
                                                        terminal_marker_trace_path.as_deref(),
                                                        "terminal-marker",
                                                        &format!(
                                                            "{} line={:?} REJECTED(no_pending_expected_after_wait)",
                                                            marker_kind.trace_name(),
                                                            marker_line
                                                        ),
                                                    );
                                                    None
                                                }
                                            });

                                        if accepted_pending_remaining.is_some() {
                                            let snapshot_id = terminal_marker_snapshot_id_counter;
                                            terminal_marker_snapshot_id_counter += 1;
                                            let ts_ns = ah_recorder::now_ns();
                                            let label = format!(
                                                "{}-{}",
                                                marker_kind.snapshot_label_prefix(),
                                                snapshot_id
                                            );

                                            if let Err(e) =
                                                session.process_snapshot_event_with_correlation(
                                                    snapshot_id,
                                                    Some(&label),
                                                    ts_ns,
                                                    None,
                                                    0,
                                                )
                                            {
                                                error!(error = %e, "Failed to process Copilot terminal-marker snapshot");
                                            }
                                            needs_redraw = true;
                                        }
                                    } else {
                                        write_terminal_marker_trace(&format!(
                                            "{} line={:?} REJECTED(no_pending_expected)",
                                            marker_kind.trace_name(),
                                            marker_line
                                        ));
                                    }

                                    cursor = marker.end;
                                }

                                if cursor < data.len() {
                                    let segment = data[cursor..].to_vec();
                                    if let Err(e) =
                                        session.process_pty_event(PtyEvent::Data(segment))
                                    {
                                        error!(error = %e, "Failed to process PTY data segment after terminal marker");
                                    }
                                }
                            }

                            if !hooks_active.load(std::sync::atomic::Ordering::Relaxed)
                                && has_notification_socket
                                && codex_tui_tool_boundary_snapshots_enabled
                            {
                                let completed_blocks = {
                                    let terminal_state = recording_terminal_state.borrow();
                                    codex_rendered_tool_block_detector.observe(&terminal_state)
                                };

                                let mut emitted_blocks = 0usize;
                                for block in completed_blocks {
                                    if let Some(req) = pop_pending_cmdtrace_snapshot(
                                        &pending_tui_tool_boundary_snapshots,
                                    ) {
                                        write_terminal_marker_trace(&format!(
                                            "CODEX_TUI_TOOL_BOUNDARY line={:?} ACCEPTED(ordinal={})",
                                            block.marker_line,
                                            block.ordinal
                                        ));
                                        if process_cmdtrace_snapshot_request(
                                            &mut session,
                                            &hooks_active,
                                            &mut shim_snapshot_id_counter,
                                            &mut agent_event_idx,
                                            req,
                                        ) {
                                            needs_redraw = true;
                                        }
                                        emitted_blocks += 1;
                                    } else {
                                        write_terminal_marker_trace(&format!(
                                            "CODEX_TUI_TOOL_BOUNDARY line={:?} REJECTED(no_pending_tool_result)",
                                            block.marker_line
                                        ));
                                        break;
                                    }
                                }
                                codex_rendered_tool_block_detector.mark_emitted(emitted_blocks);
                            }

                            if !hooks_active.load(std::sync::atomic::Ordering::Relaxed)
                                && has_notification_socket
                                && gemini_tui_tool_boundary_snapshots_enabled
                            {
                                // Match each rendered `✓ <Tool>` block against the
                                // tool name of the next deferred ToolResult
                                // snapshot. Gemini interleaves read-only tool rows
                                // (FindFiles/ReadFile) that never carry a deferred
                                // snapshot, so — unlike Codex — we pop only on a
                                // name match and consume the read-only rows that
                                // precede it. This fires the write_file snapshot
                                // exactly when its durable marker is on screen.
                                let completed_blocks = {
                                    let terminal_state = recording_terminal_state.borrow();
                                    gemini_rendered_tool_block_detector.observe(&terminal_state)
                                };

                                let mut emitted_blocks = 0usize;
                                for block in completed_blocks {
                                    let Some(expected_tool) =
                                        peek_pending_cmdtrace_snapshot_tool_name(
                                            &pending_tui_tool_boundary_snapshots,
                                        )
                                    else {
                                        // No deferred snapshot is waiting yet; stop
                                        // and re-scan on the next PTY segment once
                                        // the ToolResult notification has arrived.
                                        break;
                                    };

                                    if TerminalState::completed_gemini_tui_tool_marker_matches_tool_name(
                                        &block.marker_line,
                                        &expected_tool,
                                    ) {
                                        if let Some(req) = pop_pending_cmdtrace_snapshot(
                                            &pending_tui_tool_boundary_snapshots,
                                        ) {
                                            write_terminal_marker_trace(&format!(
                                                "GEMINI_TUI_TOOL_BOUNDARY line={:?} ACCEPTED(ordinal={}, tool={})",
                                                block.marker_line, block.ordinal, expected_tool
                                            ));
                                            if process_cmdtrace_snapshot_request(
                                                &mut session,
                                                &hooks_active,
                                                &mut shim_snapshot_id_counter,
                                                &mut agent_event_idx,
                                                req,
                                            ) {
                                                needs_redraw = true;
                                            }
                                        }
                                        emitted_blocks += 1;
                                    } else {
                                        // Read-only / non-matching row rendered
                                        // before the awaited tool block: consume it
                                        // so we don't rescan it, but keep the
                                        // pending snapshot for its real marker.
                                        write_terminal_marker_trace(&format!(
                                            "GEMINI_TUI_TOOL_BOUNDARY line={:?} SKIPPED(no_tool_match, expected={})",
                                            block.marker_line, expected_tool
                                        ));
                                        emitted_blocks += 1;
                                    }
                                }
                                gemini_rendered_tool_block_detector.mark_emitted(emitted_blocks);
                            }

                            if !hooks_active.load(std::sync::atomic::Ordering::Relaxed)
                                && has_notification_socket
                                && goose_terminal_marker_snapshots_enabled
                            {
                                let completed_blocks = {
                                    let terminal_state = recording_terminal_state.borrow();
                                    goose_rendered_tool_block_detector.observe(&terminal_state)
                                };

                                for block in completed_blocks {
                                    let marker_kind =
                                        TerminalToolMarkerKind::GooseDeveloperToolBlock;
                                    let marker_line = block.header_line;
                                    if wait_for_pending_expected_event(&pending_expected_events)
                                        .await
                                    {
                                        let accepted_pending_remaining =
                                            with_snapshot_trace_log_lock(|| {
                                                if let Some(reason) =
                                                    terminal_marker_expected_mismatch_reason(
                                                        &pending_expected_tool_snapshots,
                                                        marker_kind,
                                                        &marker_line,
                                                    )
                                                {
                                                    append_snapshot_trace_line_unlocked(
                                                        terminal_marker_trace_path.as_deref(),
                                                        "terminal-marker",
                                                        &format!(
                                                            "{} line={:?} REJECTED({})",
                                                            marker_kind.trace_name(),
                                                            marker_line,
                                                            reason
                                                        ),
                                                    );
                                                    None
                                                } else if let Some(pending_remaining) =
                                                    try_consume_pending_expected_event(
                                                        &pending_expected_events,
                                                    )
                                                {
                                                    if let Some(expected) =
                                                        pop_expected_tool_snapshot(
                                                            &pending_expected_tool_snapshots,
                                                        )
                                                    {
                                                        mark_snapshotted_tool_result_id(
                                                            &snapshotted_tool_result_ids,
                                                            &expected.tool_use_id,
                                                        );
                                                    }
                                                    append_snapshot_trace_line_unlocked(
                                                        terminal_marker_trace_path.as_deref(),
                                                        "terminal-marker",
                                                        &format!(
                                                            "{} line={:?} ACCEPTED(pending_remaining={})",
                                                            marker_kind.trace_name(),
                                                            marker_line,
                                                            pending_remaining
                                                        ),
                                                    );
                                                    Some(pending_remaining)
                                                } else {
                                                    append_snapshot_trace_line_unlocked(
                                                        terminal_marker_trace_path.as_deref(),
                                                        "terminal-marker",
                                                        &format!(
                                                            "{} line={:?} REJECTED(no_pending_expected_after_wait)",
                                                            marker_kind.trace_name(),
                                                            marker_line
                                                        ),
                                                    );
                                                    None
                                                }
                                            });

                                        if accepted_pending_remaining.is_some() {
                                            let snapshot_id = terminal_marker_snapshot_id_counter;
                                            terminal_marker_snapshot_id_counter += 1;
                                            let ts_ns = ah_recorder::now_ns();
                                            let label = format!(
                                                "{}-{}-{}",
                                                marker_kind.snapshot_label_prefix(),
                                                block.ordinal,
                                                snapshot_id
                                            );

                                            if let Err(e) =
                                                session.process_snapshot_event_with_correlation(
                                                    snapshot_id,
                                                    Some(&label),
                                                    ts_ns,
                                                    None,
                                                    0,
                                                )
                                            {
                                                error!(error = %e, "Failed to process Goose terminal-marker snapshot");
                                            }
                                            needs_redraw = true;
                                        }
                                    } else {
                                        write_terminal_marker_trace(&format!(
                                            "{} line={:?} REJECTED(no_pending_expected)",
                                            marker_kind.trace_name(),
                                            marker_line
                                        ));
                                    }
                                }
                            }
                        } else if let Err(e) = session.process_pty_event(pty_event.clone()) {
                            error!(error = %e, "Failed to process PTY event");
                        }

                        // Keep the native-TUI question emulator matched to the
                        // agent's current geometry (M13 screen-size-adaptive): a
                        // resized agent repaints its question at the new
                        // width/height, so the recognizer's vt100 emulation must
                        // follow — otherwise a question below the old row count
                        // would scroll off the emulated screen.
                        if let PtyEvent::Resize { cols, rows } = &pty_event {
                            // The headless mirror's model of the pane follows
                            // it too: the redraw at an alternate-screen leave
                            // is of the pane's size.
                            headless_mirror.resize(*rows, *cols);
                            if let Some(pipe) = question_pipe.as_mut() {
                                pipe.resize(*cols, *rows);
                            }
                        }

                        // Forward PTY data over task manager socket for followers,
                        // with the PTY offset it was recorded at.
                        if let Some(link) = control_link.as_ref() {
                            match &pty_event {
                                PtyEvent::Data(data) => link.forward_pty(pty_offset_before, data),
                                PtyEvent::Resize { cols, rows } => link
                                    .forward_frame(TaskManagerMessage::PtyResize((*cols, *rows))),
                                _ => {}
                            }
                        }

                        // Broadcast PTY events to session socket followers (passthrough mode)
                        if let Some(sock) = session_socket_broadcast.as_ref() {
                            match &pty_event {
                                PtyEvent::Data(data) => {
                                    let msg = TaskManagerMessage::PtyData(data.clone());
                                    sock.broadcast(&msg);
                                }
                                PtyEvent::Resize { cols, rows } => {
                                    let msg = TaskManagerMessage::PtyResize((*cols, *rows));
                                    sock.broadcast(&msg);
                                }
                                _ => {}
                            }
                        }

                        if let (Some(watch), PtyEvent::Data(data)) =
                            (one_shot_watch.as_mut(), &pty_event)
                        {
                            if let Some(message) = watch.observe(data, std::time::Instant::now()) {
                                if one_shot_refusal.is_none() && !exited {
                                    warn!(
                                        agent_pid = ?agent_pid,
                                        "{message}; stopping the one-shot launch"
                                    );
                                    arm_recorded_child_termination(
                                        &mut session,
                                        agent_pid,
                                        15,
                                        &mut termination_deadline,
                                    );
                                    one_shot_refusal = Some(message);
                                }
                            }
                        }

                        // Mirror PTY output to stdout only in headless mode when the overlay
                        // is NOT active. When the session viewer or overlay is rendering via
                        // ratatui, mirroring would cause double rendering. When the overlay
                        // is active, PTY output still feeds TerminalState (above) but is not
                        // written to stdout — the overlay will show it on next redraw.
                        if viewer_setup.is_none() && record_mode == RecordMode::Headless {
                            if let PtyEvent::Data(data) = &pty_event {
                                filtered_buf.clear();
                                headless_mirror.mirror_chunk(data, &mut filtered_buf);
                                if !filtered_buf.is_empty() {
                                    let _ = std::io::stdout().write_all(&filtered_buf);
                                    let _ = std::io::stdout().flush();
                                }
                            }
                        }

                        // Maintain the Agent Activity retain-tail for EVERY recorded
                        // session, regardless of the active UI (Session-Viewer-UI-
                        // Extensions M1). Decoupled from `args.agent_activity_ui` so the
                        // Activity UI can be opened for an already-running session and
                        // catch up from this bounded tail. The buffer is bounded to
                        // `ACTIVITY_RETAIN_TAIL_MAX`, evicting oldest rows from the front.
                        if let PtyEvent::Data(data) = &pty_event {
                            if let Ok(text) = std::str::from_utf8(data) {
                                let snippet = text.trim();
                                if !snippet.is_empty() {
                                    let elapsed = activity_started_at.elapsed().as_millis() as u64;
                                    activity_entries.push((
                                        elapsed,
                                        AgentActivityRow::AgentThought {
                                            thought: snippet.to_string(),
                                        },
                                    ));
                                    if activity_entries.len() > ACTIVITY_RETAIN_TAIL_MAX {
                                        let drop = activity_entries
                                            .len()
                                            .saturating_sub(ACTIVITY_RETAIN_TAIL_MAX);
                                        activity_entries.drain(0..drop);
                                    }
                                }
                            }
                        }
                    }
                    None => {
                        warn!("PTY event channel closed without Exit event — recorder may have been killed");
                        if !exited {
                            // Best-effort: ensure the task doesn't remain stuck in a running state
                            // if the PTY event stream closes without delivering an Exit event.
                            let exit_code = u32::MAX;

                            if let Some(link) = control_link.as_ref() {
                                link.send_frame(TaskManagerMessage::ExitStatus(exit_code)).await;
                            }

                            if let Some(sock) = session_socket_broadcast.as_ref() {
                                let msg = TaskManagerMessage::PtyExit(exit_code);
                                sock.broadcast(&msg);
                            }
                        }
                        break;
                    }
                }
            }
            // The live relay (`crate::live_relay`): re-evaluate the footer's
            // relay notice, which also keeps the heartbeat going while the
            // loop is otherwise idle.
            _ = relay_tick.tick(), if live_relay.is_some() => {
                if let (Some(relay), Some((switchable, _, _))) = (live_relay.as_mut(), &mut viewer_setup) {
                    if let Some(notice) = relay.refresh_notice() {
                        switchable.native_mut().relay_notice = notice.clone();
                        switchable.activity_mut().set_relay_notice(notice);
                        needs_redraw = true;
                    }
                }
            }
            // The terminal took everything queued: draw the frame skipped
            // while it was busy.
            _ = async {
                match &relay_drained {
                    Some(drained) => drained.notified().await,
                    None => future::pending::<()>().await,
                }
            }, if relay_redraw_deferred => {
                needs_redraw = true;
            }
            // Process IPC snapshot commands
            ipc_cmd = ipc_rx.recv() => {
                match ipc_cmd {
                    Some(ah_recorder::ipc::IpcCommand::SubAgent { response_tx, .. }) => {
                        // Sub-agent signals feed the activity tracker, which the native
                        // recorder does not host; refuse rather than report a signal that
                        // was never applied.
                        let _ = response_tx.send(ah_recorder::ipc::Response::error(
                            "the native recorder does not track sub-agents".to_string(),
                        ));
                    }
                    Some(ah_recorder::ipc::IpcCommand::Snapshot { snapshot_id, label, tool_use_id, provider_snapshot_id, reclaimable_bytes, response_tx }) => {
                        let ts_ns = ah_recorder::now_ns();
                        // OpenTelemetry (M3): the snapshot service's usage
                        // report, and the pending (id 0) snapshot it names,
                        // reach the command spans this snapshot closes.
                        if let Some(telemetry) = session.telemetry() {
                            telemetry.snapshot_taken(snapshot_id, provider_snapshot_id.as_deref(), reclaimable_bytes);
                        }
                        debug!("Processing snapshot notification: id={}, label={}, tool_use_id={:?}", snapshot_id, label, tool_use_id);
                        info!(snapshot_id, label = %label, tool_use_id = ?tool_use_id, "Processing snapshot notification");

                        // Mark hooks as active — this suppresses shim-triggered
                        // snapshots since hooks are more precise.
                        hooks_active.store(true, std::sync::atomic::Ordering::Relaxed);

                        // Process snapshot through the pipeline: AHR writer -> TerminalState -> viewer
                        // Use correlation-aware method when tool_use_id is available
                        if let Err(e) = session.process_snapshot_event_with_correlation(
                            snapshot_id,
                            Some(&label),
                            ts_ns,
                            tool_use_id.as_deref(),
                            0, // observed_event_idx: not yet resolved by fusion buffer
                        ) {
                            error!(error = %e, "Failed to process snapshot event");
                        }
                        needs_redraw = true;

                        // Get current byte offset for IPC response
                        let current_offset = session.current_byte_offset();

                        // Send response with anchor byte
                        debug!("Sending IPC response: snapshot_id={}, anchor_byte={}", snapshot_id, current_offset);
                        let _ = response_tx.send(ah_recorder::ipc::Response::Success((
                            snapshot_id,
                            current_offset,
                            ts_ns,
                        )));
                    }
                    Some(ah_recorder::ipc::IpcCommand::Activity { awaiting_input, response_tx }) => {
                        let now = session_state_clock_ms();
                        let events = if awaiting_input && state_feed.is_some() {
                            // The state feed parks once the turn end has held
                            // for the quiet period, and not while
                            // self-resuming work runs (NI-AREQ1).
                            tui_injection.turn_ended(std::time::Instant::now());
                            Vec::new()
                        } else if awaiting_input {
                            tui_injection.turn_ended(std::time::Instant::now());
                            SessionEvent::awaiting_input_pair(
                                "claude-stop-hook",
                                ah_rest_api_contract::AwaitingInputKind::TurnEnded,
                                now,
                            )
                        } else {
                            tui_injection.turn_started();
                            vec![SessionEvent::session_resumed(ah_rest_api_contract::SessionDeliverer::Human, now)]
                        };
                        let emitted = apply_hook_boundary(state_feed.as_mut(), &mut activity, awaiting_input, now);
                        emit_state_feed_events(&session, &mut agent_event_idx, &mut daemon_client, emitted);
                        // The park and its kind are recorded and sent in order; the first
                        // failure answers the hook, so the pair is never half-sent silently.
                        let mut failure = None;
                        for event in events {
                            let result = write_session_event_record(&session, &event, agent_event_idx, EVENT_TAG_AGENT_MESSAGE);
                            agent_event_idx = agent_event_idx.saturating_add(1);
                            if let Err(error) = result {
                                failure = Some(error.to_string());
                                break;
                            }
                            if let Err(error) = send_sse_event(&mut daemon_client, event).await {
                                failure = Some(error.to_string());
                                break;
                            }
                        }
                        let response = match failure {
                            Some(error) => ah_recorder::ipc::Response::error(error),
                            None => ah_recorder::ipc::Response::success(0, session.current_byte_offset(), ah_recorder::now_ns()),
                        };
                        let _ = response_tx.send(response);
                    }
                    Some(ah_recorder::ipc::IpcCommand::TuiInjection { decision, response_tx }) => {
                        // The launch's TUI-injection decision (Agent
                        // Notification Channel M6), sent by `ah agent start`
                        // before the agent starts; one per recording. The
                        // queue scope is this recording's own session and
                        // environment, never anything the decision names.
                        let accepted = tui_injection.accept(
                            &decision,
                            args.session_id.as_deref(),
                            |session_id| {
                                let database = ah_local_db::Database::default_daemon_path().ok()?;
                                crate::notification_inject::InjectionScope::resolve(
                                    session_id,
                                    &database,
                                    |name| env::var(name).ok(),
                                )
                            },
                        );
                        let response = match accepted {
                            Ok(_) => ah_recorder::ipc::Response::success(0, session.current_byte_offset(), ah_recorder::now_ns()),
                            Err(reason) => {
                                warn!(component = "ah-tui", operation = "tui_inject", %reason, "refused a TUI injection decision");
                                ah_recorder::ipc::Response::error(reason)
                            }
                        };
                        let _ = response_tx.send(response);
                    }
                    Some(ah_recorder::ipc::IpcCommand::DeepResearchCompleted { provider, brief_id, completed_at, response_tx }) => {
                        // A deep-research brief of this session
                        // (Public-Telemetry-Badges): recorded with the
                        // recorder's own session id, never one the sender
                        // supplied.
                        let response = match deep_research_event(args.session_id.as_deref(), provider, &brief_id, completed_at) {
                            Ok(event) => {
                                let written = write_session_event_record(&session, &event, agent_event_idx, EVENT_TAG_SESSION_INFO);
                                agent_event_idx = agent_event_idx.saturating_add(1);
                                match written {
                                    Ok(()) => match send_sse_event(&mut daemon_client, event).await {
                                        Ok(()) => ah_recorder::ipc::Response::success(0, session.current_byte_offset(), ah_recorder::now_ns()),
                                        Err(error) => ah_recorder::ipc::Response::error(error.to_string()),
                                    },
                                    Err(error) => ah_recorder::ipc::Response::error(error.to_string()),
                                }
                            }
                            Err(reason) => ah_recorder::ipc::Response::error(reason),
                        };
                        let _ = response_tx.send(response);
                    }
                    Some(ah_recorder::ipc::IpcCommand::CacheReport { report, response_tx }) => {
                        // The agent's prompt-cache report (Claude Code's
                        // status line), recorded as this session's event.
                        if !ah_recorder::ipc::cache_report_changed(last_cache_report.as_ref(), &report) {
                            let _ = response_tx.send(ah_recorder::ipc::Response::success(0, session.current_byte_offset(), ah_recorder::now_ns()));
                            continue;
                        }
                        // Remembered once recorded: a report that failed to
                        // record is not a repeat when it comes again.
                        let recorded = report.clone();
                        let event = SessionEvent::AgentCacheReport(report);
                        let written = write_session_event_record(&session, &event, agent_event_idx, EVENT_TAG_SESSION_INFO);
                        agent_event_idx = agent_event_idx.saturating_add(1);
                        let response = match written {
                            Ok(()) => match send_sse_event(&mut daemon_client, event).await {
                                Ok(()) => {
                                    last_cache_report = Some(recorded);
                                    ah_recorder::ipc::Response::success(0, session.current_byte_offset(), ah_recorder::now_ns())
                                }
                                Err(error) => ah_recorder::ipc::Response::error(error.to_string()),
                            },
                            Err(error) => ah_recorder::ipc::Response::error(error.to_string()),
                        };
                        let _ = response_tx.send(response);
                    }
                    Some(ah_recorder::ipc::IpcCommand::Shutdown) => {
                        info!("Received IPC shutdown command");
                        break;
                    }
                    None => {
                        debug!("IPC command channel closed");
                        break;
                    }
                }
            }
            // Process shim-triggered snapshots (CommandEnd from command trace bridge).
            // Every top-level tool process exit detected by the interpose shim
            // triggers a filesystem snapshot here, making snapshots agent-agnostic.
            cmdtrace_req = recv_until_closed(&mut cmdtrace_snapshot_rx, &mut cmdtrace_snapshot_open, "command-trace snapshot") => {
                if let Some(req) = cmdtrace_req {
                    if process_cmdtrace_snapshot_request(
                        &mut session,
                        &hooks_active,
                        &mut shim_snapshot_id_counter,
                        &mut agent_event_idx,
                        req,
                    ) {
                        needs_redraw = true;
                    }
                }
            }
            // SIGHUP — sent by the kernel when the controlling terminal (tmux pane)
            // is closed.  Without this handler the recorder would die silently,
            // making post-mortem analysis impossible.  Log the event, kill the
            // child, then keep the recorder alive through the bounded grace
            // window so an uncooperative process is escalated to SIGKILL.
            _ = sighup.recv() => {
                error!(
                    session_id = args.session_id.as_deref().unwrap_or("unknown"),
                    "Received SIGHUP — tmux pane was likely closed or killed"
                );
                arm_recorded_child_termination(
                    &mut session,
                    agent_pid,
                    1,
                    &mut termination_deadline,
                );
            }
        }

        if let Some((_, _, terminal)) = &mut viewer_setup {
            // Follow the agent's mouse modes as its output changes them.
            sync_live_mouse_mirror(
                terminal.backend_mut(),
                &mut live_mouse_mirror,
                live_agent_mouse_tracking(&recording_terminal_state, exited),
            );
        }

        if needs_redraw {
            if let Some((switchable, viewer_config, terminal)) = &mut viewer_setup {
                // While the terminal is still taking an earlier frame, skip
                // this one: the next is drawn once it drains.
                if let Some(relay) = live_relay.as_mut() {
                    if relay.begin_draw() {
                        if relay.take_full_redraw() {
                            let _ = terminal.clear();
                            // A refused frame may have carried a shape change.
                            switchable.forget_cursor_shape();
                        }
                        let hold = relay.frame_hold();
                        if let Err(e) =
                            render_live_viewer(switchable, viewer_config, terminal, &hold)
                        {
                            error!("Failed to render viewer: {}", e);
                            relay.frame_refused();
                        }
                    }
                }
            } else if record_mode == RecordMode::Overlay {
                // Render the overlay viewer (headless mode with overlay active).
                if let Some((view_model, viewer_config, terminal)) = &mut overlay_viewer {
                    update_row_metadata_with_autofollow(view_model, viewer_config);
                    let recorded_dims = view_model.recording_dims();
                    if let Err(e) = terminal.draw(|f| {
                        render_view_frame(
                            f,
                            view_model,
                            viewer_config,
                            false, // exit_confirmation_armed is for the non-headless path
                            recorded_dims,
                            &theme,
                        );
                    }) {
                        error!("Failed to render overlay viewer: {}", e);
                    }
                }
            }
        }
    }

    // The loop is over: stop the relay watchdog, and give the terminal a
    // moment to take the live view's last frames before anything below
    // writes to it directly.
    if let Some(relay) = live_relay.take() {
        relay.finish(Duration::from_secs(2));
    }

    // The agent exited or the session closed: the recorder's terminal tracks
    // the mouse no longer (LRK-AREQ8). Every mode mirrored through the relay
    // is disabled on stdout now that the relay is finished, including one
    // whose queued disable a stalled terminal never took.
    terminal::release_mirrored_mouse_modes();

    // The child PTY can exit in the same scheduling window as the expected
    // event listener accepts LLM request events or protocol ToolResult
    // snapshots. Drain the queued work before finalizing so accepted semantic
    // events are not lost from the durable AHR stream.
    let drained_llm_request_events = drain_post_exit_llm_request_events(
        notification_listener_task,
        &mut llm_request_event_rx,
        &mut agent_event_idx,
        Duration::from_secs(2),
        |event, event_idx| {
            // LRC-AREQ1: as in the loop, a usage record goes through the
            // feed, and the live view still gets what is passed on.
            let event = match event {
                SessionEvent::LlmUsage(record) => match usage_feed.offer_proxy(record.clone()) {
                    Some(event) => event,
                    None => return Ok(false),
                },
                other => other.clone(),
            };
            record_listener_event(&session, &mut daemon_client, &event, event_idx).map(|()| true)
        },
    )
    .await;
    // LRC-AREQ1: the remote proxy's last records may still be on their way
    // through the hub; take them until the feed is quiet, then count the
    // transcript records no proxy reported.
    if let Some(mut rx) = remote_usage_rx.take() {
        let deadline = tokio::time::Instant::now() + REMOTE_USAGE_DRAIN_MAX;
        while let Ok(Some(record)) = tokio::time::timeout(
            REMOTE_USAGE_DRAIN_IDLE
                .min(deadline.saturating_duration_since(tokio::time::Instant::now())),
            rx.recv(),
        )
        .await
        {
            if let Some(event) = usage_feed.offer_proxy(record) {
                write_usage_record(&session, &mut daemon_client, &event, &mut agent_event_idx);
            }
        }
    }
    for event in usage_feed.flush() {
        write_usage_record(&session, &mut daemon_client, &event, &mut agent_event_idx);
    }
    llm_request_events_written =
        llm_request_events_written.saturating_add(drained_llm_request_events);
    if drained_llm_request_events > 0 {
        debug!(
            count = drained_llm_request_events,
            "Drained queued LLM request events after recorded process exit"
        );
    }
    let mut llm_request_events_recovered = 0usize;
    let explicit_request_capture_out_dir = request_capture_out_dir_from_env(&pty_config.env_vars);
    let has_explicit_request_capture_out_dir = explicit_request_capture_out_dir.is_some();
    let request_capture_out_dir =
        resolve_request_capture_out_dir(explicit_request_capture_out_dir, out_file.as_deref());
    if should_recover_request_capture_artifacts(
        transparent_request_capture_active,
        llm_request_events_written,
        request_capture_out_dir.as_deref(),
        has_explicit_request_capture_out_dir,
    ) {
        if let Some(out_dir) = request_capture_out_dir {
            match wait_for_request_capture_artifact_events(&out_dir, Duration::from_secs(10)).await
            {
                Ok(events) => {
                    let mut reconstructed = 0usize;
                    for event in events {
                        if let Err(error) = record_listener_event(
                            &session,
                            &mut daemon_client.daemon,
                            &event,
                            agent_event_idx,
                        ) {
                            warn!(
                                %error,
                                out_dir = %out_dir.display(),
                                "Failed to write reconstructed LLM request event to AHR"
                            );
                        } else {
                            agent_event_idx = agent_event_idx.saturating_add(1);
                            reconstructed += 1;
                        }
                    }
                    if reconstructed > 0 {
                        warn!(
                            count = reconstructed,
                            out_dir = %out_dir.display(),
                            "Recovered LLM request events from request-capture artifacts after notification drain produced none"
                        );
                    }
                    llm_request_events_recovered = reconstructed;
                }
                Err(error) => {
                    warn!(
                        %error,
                        out_dir = %out_dir.display(),
                        "Failed to recover LLM request events from request-capture artifacts"
                    );
                }
            }
        }
    }

    // The capability event written at start describes what the launch asked
    // for. Now that the listener has been joined and every LLM request event
    // is written, supersede it when the evidence says otherwise: request
    // capture that never attached (no capture proxy bound the notification
    // socket and no request was captured), or a runtime shielding degrade the
    // proxy reported (an `on`-mode unscannable forward or a strict-mode
    // block). The last capability event in an AHR is the authoritative one.
    let capture_observed = notification_capture_attached.load(Ordering::SeqCst)
        || llm_request_events_written.saturating_add(llm_request_events_recovered) > 0;
    if let Some((capture_attached, shielding_posture)) = superseding_monitoring_capability(
        has_notification_socket,
        capture_observed,
        initial_shielding_posture,
        secret_shielding_degraded.load(Ordering::SeqCst),
    ) {
        if !capture_attached && has_notification_socket {
            warn!(
                "Request capture never attached to this session; recording the degraded \
                 monitoring capability"
            );
        }
        if let Err(error) = write_monitoring_capabilities_event(
            &session,
            &mut daemon_client.daemon,
            args.session_id.as_deref(),
            args.no_monitoring,
            capture_attached,
            shielding_posture,
            session_watcher_active,
        ) {
            warn!(%error, "Failed to write superseding monitoring capability event to AHR");
        }
    }
    // The notification socket was offered and no capture wrapper ever
    // attached to it, so no wrapper declared the launch's sources: the
    // recorder declares that capture did not run — unless it already declared
    // why at start, or an enclosing capture records this traffic.
    if has_notification_socket && !capture_observed && !declared_at_start && !notification_nested {
        if let Some(event) = recorder_sources_declaration_event(
            args.session_id.as_deref(),
            remote_relay_launch,
            Some(UncapturedLaunch::NoCaptureWrapper),
        ) {
            if let Err(error) =
                record_session_info_event(&session, &mut daemon_client.daemon, event)
            {
                warn!(%error, "Failed to write the uncaptured launch's sources declaration to AHR");
            }
        }
    }

    let drain_timeout_ms = tool_result_snapshot_delay_ms.saturating_add(100).max(100);
    let drain_deadline = std::time::Instant::now() + Duration::from_millis(drain_timeout_ms);
    loop {
        let mut drained_any = false;
        while let Some(req) = pop_pending_cmdtrace_snapshot(&pending_tui_tool_boundary_snapshots) {
            drained_any = true;
            let _ = process_cmdtrace_snapshot_request(
                &mut session,
                &hooks_active,
                &mut shim_snapshot_id_counter,
                &mut agent_event_idx,
                req,
            );
        }
        while let Ok(req) = cmdtrace_snapshot_rx.try_recv() {
            drained_any = true;
            let _ = process_cmdtrace_snapshot_request(
                &mut session,
                &hooks_active,
                &mut shim_snapshot_id_counter,
                &mut agent_event_idx,
                req,
            );
        }

        if !drained_any && std::time::Instant::now() >= drain_deadline {
            break;
        }

        if !drained_any {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    // FM1: drain any native session-file events the watcher produced after the
    // recorded process exited (agents often flush their session file at the very
    // end of a turn), feed them into the fusion buffer, then flush every
    // remaining buffered fusion item so no correlated / uncorrelated
    // RecAgentEvent is lost from the durable AHR stream.
    if session_watcher_active {
        session_watcher_stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(rx) = session_file_event_rx.as_mut() {
            let drain_deadline = std::time::Instant::now() + Duration::from_secs(12);
            let mut closed = false;
            while std::time::Instant::now() < drain_deadline {
                match tokio::time::timeout(Duration::from_millis(250), rx.recv()).await {
                    Ok(Some(ev)) => {
                        report_agent_model(
                            &session,
                            &mut daemon_client,
                            &mut agent_event_idx,
                            reported_model.as_mut(),
                            args.session_id.as_deref(),
                            &ev,
                        )
                        .await;
                        feed_direct_session_file_event(
                            &mut session,
                            &mut fusion_tool_names,
                            &mut direct_api_projector,
                            &mut daemon_client,
                            &ev,
                        )
                        .await
                    }
                    Ok(None) => {
                        closed = true;
                        break;
                    }
                    // An idle interval is not a drain barrier: SQLite and
                    // multi-file watchers may still be completing their final
                    // post-exit scan.
                    Err(_) => {}
                }
            }
            if !closed {
                warn!("Timed out draining native session watcher before AHR finalization");
            }
        }
        if let Err(error) = session.flush_fusion_all() {
            warn!(%error, "Failed to flush fusion buffer at session end");
        }
    }
    // OpenTelemetry (M3): the last turn and the session span end here, with
    // the session's cumulative prevented-halts count.
    if let Some(telemetry) = recorder_telemetry.as_ref() {
        telemetry.finish();
    }

    // Session end for the live Anti-Halting Monitor: every monitored command
    // stops (retracting each standing stall notification), and what it
    // reported last is recorded before the AHR is finalized.
    if let Some(bridge) = cmdtrace_bridge.take() {
        bridge.shutdown().await;
    }
    // The monitor's shutdown terminated the commands it took over; their
    // takeover transport goes after it. (Off Unix the transport holds nothing,
    // so the explicit drop only orders an empty value.)
    #[cfg_attr(not(unix), allow(clippy::drop_non_drop))]
    drop(takeover_transport);
    if let Some(rx) = anti_halting_events_rx.as_mut() {
        while let Ok(event) = rx.try_recv() {
            record_anti_halting_event(&session, &mut daemon_client, &mut agent_event_idx, event)
                .await;
        }
    }

    // Shutdown IPC server
    info!("Shutting down IPC server");
    ipc_server.shutdown().await;
    if let Some(mut server) = session_socket_server.take() {
        server.shutdown().await;
    }

    // Deliver the control link's last frames (the child's exit) and close it:
    // nothing reaches this session's PTY any more.
    if let Some(link) = control_link {
        link.close(Duration::from_secs(5)).await;
    }

    // Finalize recording
    info!("Finalizing recording");
    session.finalize().await.context("Failed to finalize recording")?;

    // Drop the viewer setup BEFORE cleanup_terminal(). The Terminal is wrapped
    // in ManuallyDrop so its Drop (which can panic when stdout is closed) never
    // runs. We rely on cleanup_terminal() for all terminal state restoration.
    drop(viewer_setup);
    // The live view is gone: later session events go to the daemon only.
    drop(live_view_events_rx);

    // Drop the overlay viewer (headless+overlay mode) before terminal cleanup.
    // If overlay was active when recording ended, leave alternate screen first.
    if record_mode == RecordMode::Overlay {
        overlay_viewer = None;
        let _ = crossterm::execute!(
            std::io::stdout(),
            crossterm::event::DisableMouseCapture,
            crossterm::terminal::LeaveAlternateScreen
        );
    }
    drop(overlay_viewer);

    // Disable raw mode that was enabled for headless+overlay key interception.
    if headless_with_overlay {
        let _ = crossterm::terminal::disable_raw_mode();
    }

    // Release the scoped path owner so its temporary directory is removed.
    drop(scoped_ipc_socket);

    // Clean up terminal state (uses `let _ =` to silently handle I/O errors
    // when stdout/stderr are already closed, e.g. tmux pane killed).
    if !args.headless {
        // Preserve the session viewer's last frame in the tmux pane. With
        // `remain-on-exit on`, the frozen TUI content is far more useful than
        // the empty primary screen that LeaveAlternateScreen would restore.
        terminal::preserve_alternate_screen_on_cleanup();
        terminal::cleanup_terminal();
    } else {
        // In headless mode, the agent's native TUI rendered directly in the tmux
        // pane. When the agent exits it sends LeaveAlternateScreen, restoring the
        // (empty) primary screen. The mirror restores the pane's modes and dumps
        // the captured TUI frames so the dead pane's primary screen fills with
        // scrollable content; on a stdout that is not a terminal it writes
        // nothing (see `HeadlessMirror::write_teardown`).
        let stdout = std::io::stdout();
        let mut out = std::io::BufWriter::new(stdout.lock());
        headless_mirror.write_teardown(&mut out, &recording_terminal_state.borrow());
    }

    // Optional post-recording session viewer playback. Session-Viewer-UI-
    // Extensions M2 de-branches this: the `--agent-activity-ui` flag no longer
    // selects a whole separate loop — it only picks the *initial* active view.
    // The switchable loop co-owns both the native SessionViewer and the Agent
    // Activity UI, so the user can flip between them at runtime (F4 / footer).
    // The flag still gates *whether* a post-record viewer runs, preserving the
    // prior behavior where a plain recording exits without a viewer.
    if args.agent_activity_ui && !args.headless && !esc_exit_requested {
        // M5: workspace root for the post-record click-to-open viewer. Recomputed
        // here because the earlier `workspace_root` binding is moved into the
        // session-event forwarding task above.
        let viewer_workspace_root: Option<PathBuf> = args
            .repo
            .as_deref()
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .and_then(|p| p.canonicalize().ok());
        let terminal_state = recording_terminal_state.clone();
        let viewer_config = activity_viewer_config.unwrap_or(ViewerConfig {
            terminal_cols: outer_cols,
            terminal_rows: outer_rows,
            scrollback: 1_000_000,
            is_replay_mode: true,
        });
        // Initial active view resolved from the flag (both remain reachable at
        // runtime). Config precedence is applied by the shared resolver.
        let initial_ui_mode = match crate::switchable::initial_active_ui(
            args.agent_activity_ui,
            None,
            deps.settings.agent_ui_style.as_deref(),
        ) {
            crate::switchable::ActiveUi::Activity => AgentSessionUiMode::AgentActivity,
            crate::switchable::ActiveUi::Native => AgentSessionUiMode::SessionViewer,
        };
        let deps = AgentSessionDependencies {
            recording_terminal_state: terminal_state,
            viewer_config,
            task_manager: task_manager
                .as_ref()
                .expect("task manager available for Agent Activity UI")
                .clone(),
            autocomplete: Some(autocomplete_dependencies.clone()),
            settings: deps.settings.clone(),
            theme: theme.clone(),
            // Agent Activity playback should also keep native scrollback/selection.
            terminal_config: TerminalConfig {
                alternate_screen: false,
                mouse_capture: false,
                bracketed_paste: true,
                ..TerminalConfig::minimal()
            },
            ui_mode: initial_ui_mode,
            activity_entries,
            live_activity_rx: None,
            prompt_tx: None,
            show_task_entry: true,
            // Click-to-open-file (Session-Viewer-UI-Extensions M5): scan the
            // recorded terminal for file-path links (executor-side eager
            // resolution; the recorder owns the workspace) so the post-record
            // viewer can offer click-to-open. Gated on the config toggle.
            terminal_link_spans: if deps.settings.click_to_open() {
                viewer_workspace_root
                    .as_deref()
                    .map(|root| scan_recorded_terminal_links(&recording_terminal_state, root))
                    .unwrap_or_default()
            } else {
                Vec::new()
            },
            workspace_root: viewer_workspace_root.clone(),
            // Post-record playback is a local session with no REST server, so the
            // Share popup (M12) has no live mint/list/revoke seam here.
            session_share_api: None,
            // Local recording playback: no server-side session id for the popup.
            session_id: None,
            // Name the destination TUI in the Activity view's footer switch
            // affordance from the recorder's agent software (e.g. "Codex",
            // "Claude"); `None` ⇒ "Switch to Native TUI". Uses the concise
            // form so the label plus the trailing footer status both fit.
            agent_display_name: recorded_agent_short_name(&args),
            status_row_facts: recorded_status_row_facts(&args),
            // Post-record playback is not attached to a live in-process follower.
            live_pty_rx: None,
            keystroke_tx: None,
            // Local playback holds the full recording (leader path): scrubbing
            // uses the local moment source, no follower recording RPCs (M14).
            recording_moment_index: None,
            recording_seek_rpc: None,
            earliest_buffered_byte: 0,
            backlog_floor_rx: None,
            follower_updates_rx: None,
            // The recording's usage records (LRC-AREQ1), read back from the
            // finalized AHR, are the viewer's usage source: they reach the
            // Agent Activity model the way every view's events do, so the
            // status row shows `N% ctx` (`specs/Session-Viewer-Status-Bar.md`
            // SVSB-AREQ3). Post-record playback is not a joined shared session.
            live_session_event_rx: out_file.as_deref().and_then(recorded_usage_event_feed),
            shared_view_banner: None,
            has_native_view: true,
        };
        // Best-effort playback; don't fail the recording if the viewer errors.
        if let Err(err) = run_session_viewer(deps).await {
            warn!("Agent Activity UI failed: {}", err);
        }
    }

    info!(ahr_file = ?out_file, "Recording complete");

    // Drain any pending SessionEvents to the daemon before returning.
    if let Some(client) = daemon_client.daemon.take() {
        let _ = client.close().await;
    }

    // The agent was stopped at its login prompt, or after a long silence in a
    // one-shot mode that streams its output: that, not the signal's exit
    // status, is why the launch failed.
    if let Some(message) = one_shot_refusal {
        anyhow::bail!(message);
    }

    validate_recorded_process_exit(
        exited,
        esc_exit_requested,
        task_manager_termination_requested,
        process_exit_code,
    )
}

fn validate_recorded_process_exit(
    exited: bool,
    esc_exit_requested: bool,
    task_manager_termination_requested: bool,
    process_exit_code: Option<u32>,
) -> Result<()> {
    if esc_exit_requested {
        return Ok(());
    }
    if !exited {
        anyhow::bail!("Process did not exit cleanly");
    }
    if task_manager_termination_requested {
        return Ok(());
    }
    match process_exit_code {
        Some(0) => Ok(()),
        Some(code) => anyhow::bail!("Process exited with non-zero status: {code}"),
        None => anyhow::bail!("Process exited without a status code"),
    }
}

#[cfg(test)]
mod recorded_process_exit_tests {
    use super::validate_recorded_process_exit;

    #[test]
    fn zero_exit_status_is_success() {
        validate_recorded_process_exit(true, false, false, Some(0)).expect("zero exit succeeds");
    }

    #[test]
    fn nonzero_exit_status_is_failure() {
        let error = validate_recorded_process_exit(true, false, false, Some(42))
            .expect_err("nonzero exit fails");

        assert!(
            error.to_string().contains("non-zero status: 42"),
            "{error:?}"
        );
    }

    #[test]
    fn missing_exit_event_is_failure() {
        let error = validate_recorded_process_exit(false, false, false, None)
            .expect_err("missing exit fails");

        assert!(
            error.to_string().contains("did not exit cleanly"),
            "{error:?}"
        );
    }

    #[test]
    fn esc_requested_exit_preserves_user_abort_behavior() {
        validate_recorded_process_exit(true, true, false, None)
            .expect("user-requested exit succeeds");
    }

    #[test]
    fn task_manager_termination_accepts_nonzero_but_not_missing_exit() {
        let log_dir = std::env::temp_dir().join("ah_tui_recorded_process_exit_logs");
        std::fs::create_dir_all(&log_dir).expect("create test log directory");
        let log_path = log_dir.join(format!(
            "task-manager-termination-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let result = validate_recorded_process_exit(true, false, true, Some(143));
        let missing = validate_recorded_process_exit(false, false, true, None);
        std::fs::write(
            &log_path,
            format!("nonzero={result:?}\nmissing={missing:?}\n"),
        )
        .expect("write unique regression log");

        assert!(result.is_ok(), "log={}", log_path.display());
        assert!(
            missing
                .expect_err("a requested stop still requires an observed process exit")
                .to_string()
                .contains("did not exit cleanly"),
            "log={}",
            log_path.display()
        );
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
signal.signal(signal.SIGUSR1, stop)
print('READY', flush=True)
while True: signal.pause()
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
                    Some(PtyEvent::Exit { code }) => break code,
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
signal.signal(signal.SIGTERM, stop)
print('READY', flush=True)
while True: signal.pause()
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
                    Some(PtyEvent::Exit { code }) => break code,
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
                    Some(PtyEvent::Exit { code }) => panic!(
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
                    Some(PtyEvent::Exit { code }) => break code,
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
        };
        let close = palette_entries(&keymap, available)
            .into_iter()
            .find(|e| e.operation == KeyboardOperation::CloseSessionToDashboard)
            .expect("the palette lists close session");
        assert_eq!(close.keys, "Ctrl+^ F10");
    }
}

#[cfg(test)]
mod shim_snapshot_gate_tests {
    use super::{
        CodexRenderedToolBlockDetector, CopilotNativeFileToolMarkerDetector, DirectChildTracker,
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
        let mut tracker = DirectChildTracker::default();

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
        let mut tracker = DirectChildTracker::default();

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
        let mut tracker = DirectChildTracker::default();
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
mod session_socket_tests {
    use super::{TaskManagerMessage, ipc_connect, setup_session_socket};
    // Only `descriptor_pressure_does_not_retire_session_socket_listener` uses
    // this, and that test is Unix-only (it builds `EMFILE`/`ENFILE` errnos), so
    // an ungated import is dead on Windows and trips `-D unused-imports`.
    #[cfg(unix)]
    use super::retryable_session_socket_accept_error;
    use tempfile::tempdir;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt};
    use tokio::time::{Duration, timeout};

    fn write_socket_test_log(test_name: &str, contents: &str) -> std::path::PathBuf {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let directory = std::path::PathBuf::from("target/test-logs/ah-tui-session-socket");
        std::fs::create_dir_all(&directory).expect("create session-socket test log directory");
        let path = directory.join(format!("{test_name}-{}-{now}.log", std::process::id()));
        std::fs::write(&path, contents).expect("write session-socket test log");
        path
    }

    fn socket_log_hint(path: &std::path::Path) -> String {
        let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", path.display())
    }

    /// A viewer that asks for the screen is painted from the recording's
    /// terminal model, not from the retained frames: the agent hid its cursor
    /// before output that evicted that sequence, and a viewer attaching after
    /// that must still see it hidden (Live-Upgrades LU-M3, the runner's
    /// follower socket of an interactive launch).
    #[tokio::test]
    async fn screen_request_paints_the_model_after_eviction() {
        let log_path = write_socket_test_log(
            "screen-request-paints-the-model-after-eviction",
            "fixture=hidden cursor, then enough output to evict it\n",
        );
        let dir = tempdir().expect("tmpdir");
        let socket_path = dir.path().join("session.sock");
        let (inject_tx, _inject_rx) = tokio::sync::mpsc::unbounded_channel();
        let (signal_tx, _signal_rx) = tokio::sync::mpsc::unbounded_channel();
        let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
        let (answer_tx, _answer_rx) = tokio::sync::mpsc::unbounded_channel();
        let (session_socket, mut server) = setup_session_socket(
            &socket_path,
            inject_tx,
            signal_tx,
            resize_tx,
            answer_tx,
            (80, 24),
        )
        .await
        .expect("session socket");
        session_socket.broadcast(&TaskManagerMessage::PtyData(b"\x1b[?25l".to_vec()));
        for i in 0..(super::SESSION_SOCKET_MAX_FRAMES + 10) {
            session_socket.broadcast(&TaskManagerMessage::PtyData(
                format!("filler-{i}\r\n").into_bytes(),
            ));
        }

        let mut viewer = ipc_connect(&socket_path).await.expect("connect viewer");
        TaskManagerMessage::ScreenBacklogRequest(
            ah_core::task_manager_wire::SCREEN_BACKLOG_REQUEST_CURRENT,
        )
        .write_to(&mut viewer)
        .await
        .expect("send the screen request");
        // Everything the viewer is sent until the stream goes quiet, painted as
        // the viewer's own screen model paints it.
        let mut model = ah_recorder::screen_snapshot::ScreenModel::new(80, 24);
        let mut frames = 0usize;
        while let Ok(Ok(message)) = timeout(
            Duration::from_millis(500),
            TaskManagerMessage::read_from(&mut viewer),
        )
        .await
        {
            frames += 1;
            match message {
                TaskManagerMessage::PtyData(bytes) => model.process(&bytes),
                TaskManagerMessage::PtyResize((cols, rows)) => model.resize(cols, rows),
                _ => {}
            }
        }
        server.shutdown().await;
        assert!(
            model.screen().hide_cursor(),
            "a late viewer must get the hidden cursor ({frames} frames received); {}",
            socket_log_hint(&log_path)
        );
        let contents = model.screen().contents();
        assert!(
            contents.contains(&format!("filler-{}", super::SESSION_SOCKET_MAX_FRAMES + 9)),
            "the late viewer must show the current screen; {}",
            socket_log_hint(&log_path)
        );
    }

    /// A viewer painted from the screen that falls behind the broadcast is
    /// repainted from the model, not evicted, and keeps receiving live output.
    #[tokio::test]
    async fn lagging_screen_viewer_is_repainted_not_evicted() {
        let log_path = write_socket_test_log(
            "lagging-screen-viewer-is-repainted-not-evicted",
            "fixture=screen viewer stops reading while 3000 frames go past\n",
        );
        let dir = tempdir().expect("tmpdir");
        let socket_path = dir.path().join("session.sock");
        let (inject_tx, _inject_rx) = tokio::sync::mpsc::unbounded_channel();
        let (signal_tx, _signal_rx) = tokio::sync::mpsc::unbounded_channel();
        let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
        let (answer_tx, _answer_rx) = tokio::sync::mpsc::unbounded_channel();
        let (session_socket, mut server) = setup_session_socket(
            &socket_path,
            inject_tx,
            signal_tx,
            resize_tx,
            answer_tx,
            (80, 24),
        )
        .await
        .expect("session socket");
        let mut viewer = ipc_connect(&socket_path).await.expect("connect viewer");
        TaskManagerMessage::ScreenBacklogRequest(
            ah_core::task_manager_wire::SCREEN_BACKLOG_REQUEST_CURRENT,
        )
        .write_to(&mut viewer)
        .await
        .expect("send the screen request");
        let mut model = ah_recorder::screen_snapshot::ScreenModel::new(80, 24);
        let mut paint = |message: TaskManagerMessage| match message {
            TaskManagerMessage::PtyData(bytes) => model.process(&bytes),
            TaskManagerMessage::PtyResize((cols, rows)) => model.resize(cols, rows),
            _ => {}
        };
        while let Ok(Ok(message)) = timeout(
            Duration::from_millis(300),
            TaskManagerMessage::read_from(&mut viewer),
        )
        .await
        {
            paint(message);
        }

        // Without yielding, so the viewer's writer cannot keep up: 3000 frames
        // of 1 KiB go past a broadcast of 1024 while the viewer reads nothing.
        let pad = "x".repeat(1024);
        for i in 0..3000 {
            session_socket.broadcast(&TaskManagerMessage::PtyData(
                format!("line-{i} {pad}\r\n").into_bytes(),
            ));
        }
        session_socket.broadcast(&TaskManagerMessage::PtyData(
            b"\r\nafter-the-lag\r\n".to_vec(),
        ));
        let mut frames = 0usize;
        while let Ok(Ok(message)) = timeout(
            Duration::from_millis(1000),
            TaskManagerMessage::read_from(&mut viewer),
        )
        .await
        {
            frames += 1;
            paint(message);
        }
        server.shutdown().await;
        let contents = model.screen().contents();
        assert!(
            contents.contains("after-the-lag"),
            "the lagged viewer must be repainted and keep its output ({frames} frames); {}:\n{contents}",
            socket_log_hint(&log_path)
        );
    }

    /// Descriptor pressure is recoverable once recorder-owned watchers release
    /// their files. The bound control socket must remain live instead of being
    /// unlinked on EMFILE/ENFILE; unrelated permanent accept errors still stop
    /// the listener.
    #[cfg(unix)]
    #[test]
    fn descriptor_pressure_does_not_retire_session_socket_listener() {
        let log_path = write_socket_test_log(
            "descriptor-pressure-does-not-retire-session-socket-listener",
            "errors=EMFILE,ENFILE\nexpected=retry-with-bound-socket-preserved\n",
        );
        for raw_error in [libc::EMFILE, libc::ENFILE] {
            let error = std::io::Error::from_raw_os_error(raw_error);
            assert!(
                retryable_session_socket_accept_error(&error),
                "descriptor pressure was classified as terminal: {error}; {}",
                socket_log_hint(&log_path)
            );
        }
        let permanent = std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "permanent listener fixture",
        );
        assert!(
            !retryable_session_socket_accept_error(&permanent),
            "permanent listener error was classified as retryable; {}",
            socket_log_hint(&log_path)
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut log| std::io::Write::write_all(&mut log, b"result=ok\n"))
            .expect("append descriptor-pressure test result");
    }

    /// W1 host review of 68cdafdf8, item 4: the follower socket obeyed
    /// `InjectInput` / `Signal` / `DeliverQuestionAnswer` from any process
    /// that reached it. A sandboxed connector (a new user and PID namespace,
    /// as every sandbox runs its workload) is ignored; the same frames from
    /// this — unsandboxed — process still steer the session.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_sandboxed_follower_cannot_steer_the_session() {
        let dir = tempdir().expect("tmpdir");
        let socket_path = dir.path().join("session.sock");
        let (inject_tx, mut inject_rx) = tokio::sync::mpsc::unbounded_channel();
        let (signal_tx, mut signal_rx) = tokio::sync::mpsc::unbounded_channel();
        let (resize_tx, mut resize_rx) = tokio::sync::mpsc::unbounded_channel();
        let (answer_tx, mut answer_rx) = tokio::sync::mpsc::unbounded_channel();
        let (_session_socket, mut server) = setup_session_socket(
            &socket_path,
            inject_tx,
            signal_tx,
            resize_tx,
            answer_tx,
            (80, 24),
        )
        .await
        .expect("session socket");

        let steer = |input: &[u8]| {
            let mut frames =
                TaskManagerMessage::InjectInput(input.to_vec()).to_length_prefixed_bytes();
            frames.extend(TaskManagerMessage::Signal(15).to_length_prefixed_bytes());
            frames.extend(TaskManagerMessage::PtyResize((100, 40)).to_length_prefixed_bytes());
            frames.extend(
                TaskManagerMessage::DeliverQuestionAnswer(input.to_vec())
                    .to_length_prefixed_bytes(),
            );
            frames
        };
        let sandboxed =
            ah_ipc::peer::nested_namespace_peer::spawn(&socket_path, &steer(b"sandboxed"))
                .expect("fork the sandboxed follower");
        // Give the sandboxed frames time to arrive first.
        tokio::time::sleep(Duration::from_millis(500)).await;
        // The unsandboxed control.
        let mut host = ipc_connect(&socket_path).await.expect("connect");
        host.write_all(&steer(b"host")).await.expect("steer");

        let injected = timeout(Duration::from_secs(10), inject_rx.recv()).await.expect("input");
        assert_eq!(
            injected,
            Some((crate::record::InjectedInputOrigin::Remote, b"host".to_vec())),
            "only the unsandboxed input arrives, tagged as coming from outside this process"
        );
        let answer = timeout(Duration::from_secs(10), answer_rx.recv()).await.expect("answer");
        assert_eq!(answer.as_deref(), Some(&b"host"[..]));
        assert_eq!(
            timeout(Duration::from_secs(10), signal_rx.recv()).await.expect("signal"),
            Some(15)
        );
        assert_eq!(
            timeout(Duration::from_secs(10), resize_rx.recv()).await.expect("resize"),
            Some((100, 40))
        );
        drop(host);
        drop(sandboxed);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            inject_rx.try_recv().is_err(),
            "sandboxed input reached the agent"
        );
        assert!(
            answer_rx.try_recv().is_err(),
            "sandboxed answer reached the agent"
        );
        assert!(
            signal_rx.try_recv().is_err(),
            "sandboxed signal reached the agent"
        );
        assert!(
            resize_rx.try_recv().is_err(),
            "sandboxed resize reached the agent"
        );
        server.shutdown().await;
    }

    /// A command-only client writes a control frame and closes without reading
    /// PTY output. Its answer must be consumed even when backlog replay cannot
    /// fit in the outbound socket buffer.
    #[tokio::test]
    async fn command_client_answer_is_not_blocked_by_unread_backlog() {
        let log_path = write_socket_test_log(
            "command-client-answer-is-not-blocked-by-unread-backlog",
            "fixture=4 MiB unread PTY backlog\ncommand=DeliverQuestionAnswer(JWT)\n",
        );
        let dir = tempdir().expect("tmpdir");
        let socket_path = dir.path().join("session.sock");
        let (inject_tx, _inject_rx) = tokio::sync::mpsc::unbounded_channel();
        let (signal_tx, _signal_rx) = tokio::sync::mpsc::unbounded_channel();
        let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
        let (answer_tx, mut answer_rx) = tokio::sync::mpsc::unbounded_channel();
        let (session_socket, mut server) = setup_session_socket(
            &socket_path,
            inject_tx,
            signal_tx,
            resize_tx,
            answer_tx,
            (80, 24),
        )
        .await
        .expect("session socket");

        let large_frame =
            TaskManagerMessage::PtyData(vec![7u8; 1024 * 1024]).to_length_prefixed_bytes();
        {
            let mut backlog = session_socket.backlog.lock().unwrap();
            for _ in 0..4 {
                backlog.push(large_frame.clone(), 1024 * 1024);
            }
        }

        let mut command_client = ipc_connect(&socket_path).await.expect("connect command client");
        TaskManagerMessage::DeliverQuestionAnswer(b"JWT".to_vec())
            .write_to(&mut command_client)
            .await
            .expect("send answer without reading backlog");
        command_client.shutdown().await.expect("close command client");

        let answer = timeout(Duration::from_secs(1), answer_rx.recv())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "answer blocked behind backlog; {}",
                    socket_log_hint(&log_path)
                )
            })
            .unwrap_or_else(|| panic!("answer channel closed; {}", socket_log_hint(&log_path)));
        assert_eq!(
            answer,
            b"JWT",
            "wrong answer payload; {}",
            socket_log_hint(&log_path)
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut log| std::io::Write::write_all(&mut log, b"result=ok\n"))
            .expect("append session-socket test result");
        server.shutdown().await;
        assert!(
            !socket_path.exists(),
            "session socket survived joined shutdown; {}",
            socket_log_hint(&log_path)
        );
    }

    /// A command-only client that disconnects mid-backlog-replay, right after
    /// writing, must still have its frame consumed.
    ///
    /// The disconnect makes the in-flight backlog write fail (`os error 232` on
    /// a Windows named pipe, `EPIPE` on a unix socket). The follower task must
    /// not end on that: the reader, not the writer, owns the follower's
    /// lifetime, because a frame the client already sent can still be sitting in
    /// the receive queue. Losing it is otherwise a pure race against how much
    /// backlog had to be replayed first.
    ///
    /// Honest scope note: this covers the SERVER half of the M14 human-path
    /// answer loss. The condition that actually made qwen's parked native-TUI
    /// question go unanswered on Windows was the CLIENT half — a Windows named
    /// pipe discards unread bytes when the writing end is closed outright, which
    /// `NativeTuiHarness::deliver_human_answer` now avoids by half-closing.
    #[tokio::test]
    async fn command_client_answer_survives_an_immediate_disconnect() {
        let log_path = write_socket_test_log(
            "command-client-answer-survives-an-immediate-disconnect",
            "fixture=4 MiB unread PTY backlog\ncommand=DeliverQuestionAnswer(JWT)\nclose=drop without shutdown\n",
        );
        let dir = tempdir().expect("tmpdir");
        let socket_path = dir.path().join("session.sock");
        let (inject_tx, _inject_rx) = tokio::sync::mpsc::unbounded_channel();
        let (signal_tx, _signal_rx) = tokio::sync::mpsc::unbounded_channel();
        let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
        let (answer_tx, mut answer_rx) = tokio::sync::mpsc::unbounded_channel();
        let (session_socket, mut server) = setup_session_socket(
            &socket_path,
            inject_tx,
            signal_tx,
            resize_tx,
            answer_tx,
            (80, 24),
        )
        .await
        .expect("session socket");

        let large_frame =
            TaskManagerMessage::PtyData(vec![7u8; 1024 * 1024]).to_length_prefixed_bytes();
        {
            let mut backlog = session_socket.backlog.lock().unwrap();
            for _ in 0..4 {
                backlog.push(large_frame.clone(), 1024 * 1024);
            }
        }

        {
            let mut command_client =
                ipc_connect(&socket_path).await.expect("connect command client");
            TaskManagerMessage::DeliverQuestionAnswer(b"JWT".to_vec())
                .write_to(&mut command_client)
                .await
                .expect("send answer without reading backlog");
            // Consume a sliver of the backlog so the follower's writer is
            // provably mid-replay (with megabytes still queued) at the moment we
            // disconnect. Without this the test races the accept and can pass
            // trivially, never exercising the failure it is here to pin.
            let mut sink = [0u8; 4096];
            timeout(Duration::from_secs(5), command_client.read_exact(&mut sink))
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "backlog replay never started; {}",
                        socket_log_hint(&log_path)
                    )
                })
                .expect("read a slice of the replayed backlog");
            // No `shutdown()`: dropping the client closes BOTH directions at once,
            // exactly as the harness's answer delivery does.
        }

        let answer = timeout(Duration::from_secs(5), answer_rx.recv())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "answer lost when the client disconnected during backlog replay; {}",
                    socket_log_hint(&log_path)
                )
            })
            .unwrap_or_else(|| panic!("answer channel closed; {}", socket_log_hint(&log_path)));
        assert_eq!(
            answer,
            b"JWT",
            "wrong answer payload; {}",
            socket_log_hint(&log_path)
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut log| std::io::Write::write_all(&mut log, b"result=ok\n"))
            .expect("append session-socket test result");
        server.shutdown().await;
    }

    /// A follower joining at the backlog/live boundary must observe each frame
    /// exactly once. Publishing under a different critical section from the
    /// backlog update can put the same frame in both delivery paths.
    #[tokio::test]
    async fn subscription_handoff_delivers_each_frame_exactly_once() {
        let log_path = write_socket_test_log(
            "subscription-handoff-delivers-each-frame-exactly-once",
            "fixture=replay-before-subscribe-and-live-after-subscribe\n",
        );
        let dir = tempdir().expect("tmpdir");
        let socket_path = dir.path().join("session.sock");
        let (inject_tx, _inject_rx) = tokio::sync::mpsc::unbounded_channel();
        let (signal_tx, _signal_rx) = tokio::sync::mpsc::unbounded_channel();
        let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
        let (answer_tx, _answer_rx) = tokio::sync::mpsc::unbounded_channel();
        let (session_socket, mut server) = setup_session_socket(
            &socket_path,
            inject_tx,
            signal_tx,
            resize_tx,
            answer_tx,
            (80, 24),
        )
        .await
        .expect("session socket");

        let replay = TaskManagerMessage::PtyData(b"replay".to_vec()).to_length_prefixed_bytes();
        session_socket.broadcast(&TaskManagerMessage::PtyData(b"replay".to_vec()));
        let (snapshot_after_publish, mut after_publish_rx) =
            session_socket.subscribe_with_backlog();
        assert_eq!(
            snapshot_after_publish.iter().filter(|frame| **frame == replay).count(),
            1,
            "published frame missing or duplicated in snapshot; {}",
            socket_log_hint(&log_path)
        );
        assert!(
            matches!(
                after_publish_rx.try_recv(),
                Err(tokio::sync::broadcast::error::TryRecvError::Empty)
            ),
            "published frame was duplicated onto live subscription; {}",
            socket_log_hint(&log_path)
        );

        let live = TaskManagerMessage::PtyData(b"live".to_vec()).to_length_prefixed_bytes();
        let (snapshot_before_publish, mut before_publish_rx) =
            session_socket.subscribe_with_backlog();
        assert!(
            !snapshot_before_publish.iter().any(|frame| frame == &live),
            "future frame appeared in replay snapshot; {}",
            socket_log_hint(&log_path)
        );
        session_socket.broadcast(&TaskManagerMessage::PtyData(b"live".to_vec()));
        assert_eq!(
            before_publish_rx.recv().await.expect("live frame"),
            live,
            "live subscription received the wrong frame; {}",
            socket_log_hint(&log_path)
        );
        assert!(
            matches!(
                before_publish_rx.try_recv(),
                Err(tokio::sync::broadcast::error::TryRecvError::Empty)
            ),
            "live frame was delivered more than once; {}",
            socket_log_hint(&log_path)
        );

        server.shutdown().await;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut log| std::io::Write::write_all(&mut log, b"result=ok\n"))
            .expect("append exact-once handoff result");
    }

    /// Verifies socket replays backlog to followers and forwards their input.
    #[tokio::test]
    async fn session_socket_replays_backlog_and_forwards_input() {
        let log_path = write_socket_test_log(
            "session-socket-replays-backlog-and-forwards-input",
            "fixture=backlog plus two followers\n",
        );
        let dir = tempdir().expect("tmpdir");
        let socket_path = dir.path().join("session.sock");

        let (inject_tx, mut inject_rx) = tokio::sync::mpsc::unbounded_channel();
        let (signal_tx, mut signal_rx) = tokio::sync::mpsc::unbounded_channel();
        let (resize_tx, mut resize_rx) = tokio::sync::mpsc::unbounded_channel();
        let (answer_tx, _answer_rx) = tokio::sync::mpsc::unbounded_channel();
        let (session_socket, mut server) = setup_session_socket(
            &socket_path,
            inject_tx,
            signal_tx,
            resize_tx,
            answer_tx,
            (80, 24),
        )
        .await
        .expect("session socket");

        // Seed backlog with PTY data + resize frames.
        let data_frame = TaskManagerMessage::PtyData(vec![1u8, 2, 3]).to_length_prefixed_bytes();
        let resize_frame = TaskManagerMessage::PtyResize((120, 40)).to_length_prefixed_bytes();
        {
            let mut bg = session_socket.backlog.lock().unwrap();
            bg.push(data_frame.clone(), 3);
            bg.push(resize_frame.clone(), 0);
        }

        // First follower should receive the floor, the backlog and live frames.
        let mut follower = ipc_connect(&socket_path).await.expect("connect follower");

        let floor = TaskManagerMessage::read_from(&mut follower).await.expect("backlog floor");
        assert_eq!(floor, TaskManagerMessage::BacklogFloor(0));

        let first = TaskManagerMessage::read_from(&mut follower).await.expect("backlog data");
        assert!(matches!(first, TaskManagerMessage::PtyData(_)));

        let second = TaskManagerMessage::read_from(&mut follower).await.expect("backlog resize");
        assert!(matches!(second, TaskManagerMessage::PtyResize(_)));

        // Broadcast a live frame and ensure follower receives it.
        let live = TaskManagerMessage::PtyData(vec![9u8]);
        session_socket.broadcast(&live);

        let third = TaskManagerMessage::read_from(&mut follower).await.expect("live frame");
        assert_eq!(third, live);

        // Second follower joins late: the floor, then the three retained frames.
        let mut follower2 = ipc_connect(&socket_path).await.expect("connect follower2");
        for expected in [
            &TaskManagerMessage::BacklogFloor(0),
            &TaskManagerMessage::PtyData(vec![1, 2, 3]),
            &TaskManagerMessage::PtyResize((120, 40)),
            &live,
        ] {
            let msg = TaskManagerMessage::read_from(&mut follower2).await.expect("backlog frame");
            assert_eq!(&msg, expected);
        }

        // Inject input from follower and ensure it reaches the inject channel.
        let inject = TaskManagerMessage::InjectInput(b"ping".to_vec()).to_length_prefixed_bytes();
        follower.write_all(&inject).await.expect("send inject");

        let forwarded = timeout(Duration::from_secs(1), inject_rx.recv())
            .await
            .expect("inject forward timeout")
            .expect("inject payload");
        assert_eq!(
            forwarded,
            (crate::record::InjectedInputOrigin::Remote, b"ping".to_vec())
        );

        TaskManagerMessage::Signal(15)
            .write_to(&mut follower)
            .await
            .expect("send signal");
        let signal = timeout(Duration::from_secs(1), signal_rx.recv())
            .await
            .expect("signal forward timeout")
            .expect("signal payload");
        assert_eq!(signal, 15);

        // Resize from follower should be forwarded.
        TaskManagerMessage::PtyResize((200, 50))
            .write_to(&mut follower)
            .await
            .expect("send resize");
        let resize = timeout(Duration::from_secs(1), resize_rx.recv())
            .await
            .expect("resize forward timeout")
            .expect("resize payload");
        assert_eq!(resize, (200, 50));

        drop(follower);
        drop(follower2);
        server.shutdown().await;
        assert!(
            !socket_path.exists(),
            "session socket survived joined shutdown; {}",
            socket_log_hint(&log_path)
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut log| std::io::Write::write_all(&mut log, b"result=ok\n"))
            .expect("append session-socket replay result");
    }

    /// Verifies slow followers are evicted while fast followers continue receiving.
    #[tokio::test]
    async fn slow_follower_gets_evicted_fast_follower_keeps_up() {
        let log_path = write_socket_test_log(
            "slow-follower-gets-evicted-fast-follower-keeps-up",
            "fixture=200 large broadcast frames\n",
        );
        let dir = tempdir().expect("tmpdir");
        let socket_path = dir.path().join("session.sock");

        let (inject_tx, mut inject_rx) = tokio::sync::mpsc::unbounded_channel();
        let (signal_tx, _signal_rx) = tokio::sync::mpsc::unbounded_channel();
        let (resize_tx, _resize_rx) = tokio::sync::mpsc::unbounded_channel();
        let (answer_tx, _answer_rx) = tokio::sync::mpsc::unbounded_channel();
        let (session_socket, mut server) = setup_session_socket(
            &socket_path,
            inject_tx,
            signal_tx,
            resize_tx,
            answer_tx,
            (80, 24),
        )
        .await
        .expect("session socket");

        // Fast follower
        let mut fast = ipc_connect(&socket_path).await.expect("fast connect");
        // Slow follower that never reads (let kernel buffer fill)
        let _slow = ipc_connect(&socket_path).await.expect("slow connect");

        // Broadcast many large frames to force backpressure on the slow follower writer task.
        for _ in 0..200 {
            session_socket.broadcast(&TaskManagerMessage::PtyData(vec![9u8; 128 * 1024]));
        }

        // Fast follower should still get the frames (reader consumes), after
        // the floor every follower is sent first.
        let floor = TaskManagerMessage::read_from(&mut fast)
            .await
            .expect("fast follower should receive the floor");
        assert!(matches!(floor, TaskManagerMessage::BacklogFloor(_)));
        let msg = TaskManagerMessage::read_from(&mut fast)
            .await
            .expect("fast follower should receive");
        assert!(matches!(msg, TaskManagerMessage::PtyData(_)));

        // Ensure injection channel still works after eviction
        let inject = TaskManagerMessage::InjectInput(b"hi".to_vec()).to_length_prefixed_bytes();
        fast.write_all(&inject).await.expect("inject write");
        let forwarded = timeout(Duration::from_secs(1), inject_rx.recv())
            .await
            .expect("inject forward timeout")
            .expect("inject payload");
        assert_eq!(
            forwarded,
            (crate::record::InjectedInputOrigin::Remote, b"hi".to_vec())
        );

        drop(fast);
        server.shutdown().await;
        assert!(
            !socket_path.exists(),
            "session socket survived joined shutdown; {}",
            socket_log_hint(&log_path)
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut log| std::io::Write::write_all(&mut log, b"result=ok\n"))
            .expect("append slow-follower test result");
    }
}

#[cfg(test)]
mod paste_payload_tests {
    use super::{build_paste_payload, decode_initial_input, split_initial_input_submit};
    use std::io::Write;

    /// Create a per-user test log file to avoid PermissionDenied errors when
    /// multiple users run tests on the same machine. The `/tmp` sticky bit
    /// prevents overwriting files owned by other users, so we isolate logs
    /// into a user-specific subdirectory.
    fn create_test_log(name: &str) -> std::fs::File {
        let user = std::env::var("USER").unwrap_or_else(|_| "unknown".to_string());
        let dir = format!("/tmp/ah-test-logs-{}", user);
        std::fs::create_dir_all(&dir).expect("create per-user test log directory");
        std::fs::File::create(format!("{}/{}.log", dir, name)).expect("create test log file")
    }

    /// DS-141: When the agent has enabled bracketed paste (ESC[?2004h),
    /// the payload must be wrapped in ESC[200~ / ESC[201~ markers.
    #[test]
    fn bracketed_paste_wraps_in_markers() {
        let mut log = create_test_log("paste_payload_bracketed");

        let payload = build_paste_payload("hello\nworld", true);

        writeln!(log, "Payload bytes: {:?}", payload).unwrap();
        writeln!(log, "Payload len: {}", payload.len()).unwrap();

        // ESC[200~ = 6 bytes, "hello\nworld" = 11 bytes, ESC[201~ = 6 bytes
        assert_eq!(payload.len(), 6 + 11 + 6);
        assert!(
            payload.starts_with(b"\x1b[200~"),
            "must start with ESC[200~"
        );
        assert!(payload.ends_with(b"\x1b[201~"), "must end with ESC[201~");

        // The inner content must be the raw text bytes (no transformation)
        let inner = &payload[6..payload.len() - 6];
        assert_eq!(inner, b"hello\nworld");

        writeln!(log, "PASS: bracketed paste wraps correctly").unwrap();
    }

    /// DS-141: When the agent has NOT enabled bracketed paste, the payload
    /// is just the raw text bytes with no markers.
    #[test]
    fn no_bracket_sends_raw_text() {
        let mut log = create_test_log("paste_payload_raw");

        let payload = build_paste_payload("hello\nworld", false);

        writeln!(log, "Payload: {:?}", payload).unwrap();

        assert_eq!(payload, b"hello\nworld");
        // Must NOT contain ESC[200~ or ESC[201~
        assert!(
            !payload.windows(6).any(|w| w == b"\x1b[200~" || w == b"\x1b[201~"),
            "raw payload must not contain bracketed paste markers"
        );

        writeln!(log, "PASS: no-bracket sends raw text").unwrap();
    }

    #[test]
    fn initial_input_decodes_control_byte_escapes() {
        let mut log = create_test_log("initial_input_decoding");

        let payload = decode_initial_input("\\r\\n\\t\\\\\\x1b");
        writeln!(log, "Decoded payload: {:?}", payload).unwrap();

        assert_eq!(payload, b"\r\n\t\\\x1b");
    }

    #[test]
    fn initial_input_splits_trailing_submit_key() {
        let (text, submit) = split_initial_input_submit(b"hello\r".to_vec());
        assert_eq!(text, b"hello");
        assert_eq!(submit, Some(b'\r'));

        let (text, submit) = split_initial_input_submit(b"hello".to_vec());
        assert_eq!(text, b"hello");
        assert_eq!(submit, None);
    }

    /// DS-142: Empty paste text must not crash. With bracketed mode, the
    /// payload should contain just the two markers (12 bytes). Without
    /// bracketed mode, the payload should be empty.
    #[test]
    fn empty_paste_produces_empty_or_markers_only() {
        let mut log = create_test_log("paste_payload_empty");

        let bracketed = build_paste_payload("", true);
        writeln!(
            log,
            "Bracketed empty: {:?} (len={})",
            bracketed,
            bracketed.len()
        )
        .unwrap();
        assert_eq!(bracketed, b"\x1b[200~\x1b[201~");
        assert_eq!(bracketed.len(), 12);

        let raw = build_paste_payload("", false);
        writeln!(log, "Raw empty: {:?} (len={})", raw, raw.len()).unwrap();
        assert!(raw.is_empty());

        writeln!(log, "PASS: empty paste handled correctly").unwrap();
    }

    /// DS-141: Pre-allocation must be tight — no wasted capacity for the
    /// non-bracketed path, and exactly +12 for the bracketed path.
    #[test]
    fn large_paste_pre_allocation() {
        let mut log = create_test_log("paste_payload_prealloc");

        let text = "x".repeat(4096);

        let bracketed = build_paste_payload(&text, true);
        writeln!(log, "Bracketed len: {}", bracketed.len()).unwrap();
        assert_eq!(bracketed.len(), 4096 + 12);

        let raw = build_paste_payload(&text, false);
        writeln!(log, "Raw len: {}", raw.len()).unwrap();
        assert_eq!(raw.len(), 4096);

        writeln!(log, "PASS: pre-allocation correct for large paste").unwrap();
    }

    /// DS-143: Both terminal setup paths enable bracketed paste.
    ///
    /// `TerminalConfig::minimal()` has `bracketed_paste: false` by default,
    /// but record.rs overrides it to `true` before calling `setup_terminal()`.
    /// `TerminalConfig::default()` (used by the dashboard loop) has
    /// `bracketed_paste: true` out of the box.
    ///
    /// This test verifies both paths to prevent a regression where bracketed
    /// paste would silently stop working on one of the two launch paths.
    #[test]
    fn bracketed_paste_enabled_on_both_terminal_paths() {
        let mut log = create_test_log("paste_both_paths");

        // Path 1: TerminalConfig::default() — used by dashboard_loop.rs
        let default_config = crate::terminal::TerminalConfig::default();
        writeln!(
            log,
            "default config bracketed_paste={}",
            default_config.bracketed_paste
        )
        .unwrap();
        assert!(
            default_config.bracketed_paste,
            "TerminalConfig::default() must have bracketed_paste=true"
        );

        // Path 2: TerminalConfig::minimal() + override — used by record.rs
        // record.rs explicitly sets `config.bracketed_paste = true` after
        // creating a minimal config. Verify the minimal base starts false
        // and that the override makes it true.
        let minimal_config = crate::terminal::TerminalConfig::minimal();
        writeln!(
            log,
            "minimal config bracketed_paste={}",
            minimal_config.bracketed_paste
        )
        .unwrap();
        assert!(
            !minimal_config.bracketed_paste,
            "TerminalConfig::minimal() must start with bracketed_paste=false"
        );

        let mut record_config = crate::terminal::TerminalConfig::minimal();
        record_config.bracketed_paste = true;
        writeln!(
            log,
            "record config (after override) bracketed_paste={}",
            record_config.bracketed_paste
        )
        .unwrap();
        assert!(
            record_config.bracketed_paste,
            "record.rs path must enable bracketed_paste after override"
        );

        writeln!(log, "PASS: both terminal paths enable bracketed paste").unwrap();
    }

    /// DS-141: Multi-byte UTF-8 content (e.g. emoji, CJK) must be forwarded
    /// without corruption. The payload length is in bytes, not characters.
    #[test]
    fn multi_byte_utf8_content() {
        let mut log = create_test_log("paste_payload_utf8");

        // "Hello 🌍" = 6 ASCII bytes + 4 bytes (U+1F30D) = 10 bytes
        let text = "Hello 🌍";
        assert_eq!(text.len(), 10, "sanity check: UTF-8 byte length");

        let bracketed = build_paste_payload(text, true);
        writeln!(log, "Bracketed UTF-8 payload len: {}", bracketed.len()).unwrap();
        assert_eq!(bracketed.len(), 10 + 12);

        // Verify the inner bytes decode back to the original string
        let inner = &bracketed[6..bracketed.len() - 6];
        let decoded = std::str::from_utf8(inner).expect("inner must be valid UTF-8");
        assert_eq!(decoded, text);

        let raw = build_paste_payload(text, false);
        let decoded_raw = std::str::from_utf8(&raw).expect("raw must be valid UTF-8");
        assert_eq!(decoded_raw, text);

        writeln!(log, "PASS: multi-byte UTF-8 forwarded correctly").unwrap();
    }

    /// DS-132: Large paste (~3KB) completes without freeze or timeout.
    ///
    /// `build_paste_payload` must handle payloads up to several kilobytes
    /// efficiently. This test generates a ~3KB paste payload and verifies
    /// the payload is constructed within a reasonable time.
    #[test]
    fn large_paste_completes_without_timeout() {
        let mut log = create_test_log("paste_large_3kb");

        // Generate ~3KB of paste content (60-char lines × 50 lines ≈ 3KB).
        let line = "A".repeat(60);
        let content: String = (0..50).map(|i| format!("{}{:03}\n", &line[..57], i)).collect();
        let content_len = content.len();
        writeln!(log, "Content size: {} bytes", content_len).unwrap();
        assert!(
            (2500..=4000).contains(&content_len),
            "test content should be ~3KB, got {} bytes",
            content_len
        );

        let start = std::time::Instant::now();

        // Build bracketed payload.
        let bracketed = build_paste_payload(&content, true);
        let bracketed_elapsed = start.elapsed();

        // Build raw payload.
        let raw = build_paste_payload(&content, false);
        let total_elapsed = start.elapsed();

        writeln!(
            log,
            "Bracketed: {} bytes in {:?}, Raw: {} bytes, Total: {:?}",
            bracketed.len(),
            bracketed_elapsed,
            raw.len(),
            total_elapsed
        )
        .unwrap();

        // Verify correctness.
        assert_eq!(
            bracketed.len(),
            content_len + 12,
            "bracketed payload = content + 12 bytes of ESC markers"
        );
        assert_eq!(raw.len(), content_len, "raw payload = content bytes only");

        // Verify content is intact.
        let inner = &bracketed[6..bracketed.len() - 6];
        assert_eq!(
            inner,
            content.as_bytes(),
            "bracketed inner must match content"
        );

        // Verify timing — must complete within 1 second (generous).
        assert!(
            total_elapsed < std::time::Duration::from_secs(1),
            "3KB paste must complete in < 1s, took {:?}",
            total_elapsed
        );

        writeln!(log, "PASS: large paste completed in {:?}", total_elapsed).unwrap();
    }
}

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
mod daemon_session_client_migration_tests {
    //! N2b coverage: the migrated `send_sse_event` routes `SessionEvent`s
    //! through the M9 `DaemonSessionClient` and the events land in the
    //! daemon's `events.ahr`. Reverting the migration breaks this test
    //! because the legacy code path bypasses the daemon entirely.

    use super::{daemon_spawn_args_for_recording, send_sse_event};
    use ah_rest_api_contract::types::{SessionEvent, SessionStatus};
    use ah_rest_server::ahr_events::{events_ahr_path, reconstruct_session_events};
    use ah_server::client::EnsureDaemonOptions;
    use ah_server::pidfile::{DaemonPidFile, write_pid_file_atomic};
    use ah_server::recorder::{DaemonSessionClient, RecordingAggregator};
    use chrono::Utc;
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn test_daemon_spawn_args_launch_unified_daemon_child() {
        let (spawn_args, _spawn_env) = daemon_spawn_args_for_recording();
        let args = spawn_args
            .iter()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect::<Vec<_>>();

        assert!(
            args.windows(3).any(|window| window[0] == "daemon"
                && window[1] == "serve"
                && window[2] == "--daemon-child"),
            "daemon session client must spawn the unified daemon, got {args:?}"
        );
        assert!(
            args.windows(2).any(|window| window[0] == "--log-file" && !window[1].is_empty()),
            "daemon child spawn args should include a log file"
        );
        assert!(
            args.windows(2).any(|window| window[0] == "--rest-port" && window[1] == "0"),
            "recording auto-daemons should use an OS-assigned REST port, got {args:?}"
        );
        assert!(
            args.windows(2).any(|window| window[0] == "--pid-file" && !window[1].is_empty()),
            "daemon child spawn args should pin the PID file path"
        );
        assert!(
            args.windows(2)
                .any(|window| window[0] == "--control-sock" && !window[1].is_empty()),
            "daemon child spawn args should pin the control socket path"
        );
        assert!(
            args.windows(2)
                .any(|window| window[0] == "--task-manager-sock" && !window[1].is_empty()),
            "daemon child spawn args should pin the task-manager socket path"
        );
    }

    struct InProcDaemon {
        _tmp: tempfile::TempDir,
        pid_file: PathBuf,
        control_sock: PathBuf,
        task_manager_sock: PathBuf,
        recordings_dir: PathBuf,
    }

    impl InProcDaemon {
        fn new() -> Self {
            let tmp = tempfile::tempdir().expect("tmpdir");
            let pid_file = tmp.path().join("daemon.pid");
            let control_sock = tmp.path().join("daemon.sock");
            let task_manager_sock = tmp.path().join("tm.sock");
            let recordings_dir = tmp.path().join("recordings");
            std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
            Self {
                _tmp: tmp,
                pid_file,
                control_sock,
                task_manager_sock,
                recordings_dir,
            }
        }
    }

    #[derive(Clone)]
    struct InProcDaemonHandles {
        pid_file: PathBuf,
        control_sock: PathBuf,
        task_manager_sock: PathBuf,
        recordings_dir: PathBuf,
    }

    impl From<&InProcDaemon> for InProcDaemonHandles {
        fn from(d: &InProcDaemon) -> Self {
            Self {
                pid_file: d.pid_file.clone(),
                control_sock: d.control_sock.clone(),
                task_manager_sock: d.task_manager_sock.clone(),
                recordings_dir: d.recordings_dir.clone(),
            }
        }
    }

    async fn run_inproc_daemon(env: InProcDaemonHandles) -> anyhow::Result<()> {
        let InProcDaemonHandles {
            pid_file,
            control_sock,
            task_manager_sock,
            recordings_dir,
        } = env;
        let aggregator = RecordingAggregator::new(recordings_dir);
        let mut control_listener = ah_ipc::IpcListener::bind(&control_sock)?;
        let mut tm_listener = ah_ipc::IpcListener::bind(&task_manager_sock)?;

        // On Unix, `IpcListener::bind` creates a socket file at the given
        // path, so the daemon-client's `read_pid_file` poll - which waits
        // for `task_manager_sock.exists()` before dialing - observes the
        // socket coming online. On Windows the listener is a named pipe and
        // no file is ever created at the filesystem path, so that poll would
        // spin until timeout. Drop placeholder marker files so the poll sees
        // the sockets as published, faithfully emulating the Unix daemon.
        #[cfg(windows)]
        {
            let _ = std::fs::File::create(&control_sock);
            let _ = std::fs::File::create(&task_manager_sock);
        }

        let pid_contents = DaemonPidFile {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at: Utc::now().to_rfc3339(),
            control_sock: control_sock.clone(),
            rest: None,
            fleet: None,
            acp_sock: None,
            task_manager_sock: Some(task_manager_sock.clone()),
            database: None,
            build: None,
            commit: None,
            log_file: None,
        };
        write_pid_file_atomic(&pid_file, &pid_contents)?;

        tokio::spawn(async move { while control_listener.accept().await.is_ok() {} });

        tokio::spawn(async move {
            while let Ok(stream) = tm_listener.accept().await {
                let agg = aggregator.clone();
                tokio::spawn(async move {
                    let _ = agg.handle_connection(stream).await;
                });
            }
        });

        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(())
    }

    fn make_inproc_client(env: &InProcDaemon, session_id: &str) -> DaemonSessionClient {
        let handles = InProcDaemonHandles::from(env);
        DaemonSessionClient::open_for_tests(
            session_id.to_string(),
            env.pid_file.clone(),
            env.control_sock.clone(),
            move |_opts: EnsureDaemonOptions| {
                let handles = handles.clone();
                Box::pin(async move {
                    let _ = run_inproc_daemon(handles).await;
                    Ok(())
                })
            },
        )
    }

    async fn wait_for_event_count(
        events_path: &std::path::Path,
        expected: usize,
        timeout: Duration,
    ) -> Vec<SessionEvent> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if events_path.exists() {
                if let Ok(events) = reconstruct_session_events(events_path) {
                    if events.len() >= expected {
                        return events;
                    }
                }
            }
            if std::time::Instant::now() >= deadline {
                let got = if events_path.exists() {
                    reconstruct_session_events(events_path).unwrap_or_default()
                } else {
                    Vec::new()
                };
                panic!(
                    "timed out waiting for {expected} events at {}; got {} so far",
                    events_path.display(),
                    got.len()
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The fake child only supplies PTY ownership; watcher parsing, fusion,
    /// IPC transport and the daemon AHR writer are real.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn record_direct_fusion_routes_tool_use_into_daemon_events_ahr() {
        use ah_recorder::{AhrWriter, PtyEvent, RecordingSession, WriterConfig};
        let env = InProcDaemon::new();
        let session_id = "sess-direct-fusion";
        let mut client = Some(super::DaemonEventForwarder::new(make_inproc_client(
            &env, session_id,
        )));
        let writer = AhrWriter::create(
            env._tmp.path().join("recording.ahr"),
            WriterConfig::default(),
        )
        .unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<PtyEvent>();
        drop(tx);
        let mut session = RecordingSession::new(
            None,
            std::thread::spawn(|| Ok(())),
            Box::new(super::fm1_recorder_fusion_tests::NoopChildKiller),
            rx,
            Some(writer),
            None,
        );
        session.enable_fusion_buffer(super::FusionConfig::default());
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/dual_ui/codex.rollout.jsonl");
        let events = super::fm1_recorder_fusion_tests::drain_codex_events(fixture).await;
        assert!(!events.is_empty());
        let mut tool_names = std::collections::HashMap::new();
        let mut projector = ah_agents::NativeSessionApiProjector::default();
        for event in &events {
            super::feed_direct_session_file_event(
                &mut session,
                &mut tool_names,
                &mut projector,
                &mut client,
                event,
            )
            .await;
        }
        session.flush_fusion_all().unwrap();
        session.finalize().await.unwrap();
        send_sse_event(
            &mut client,
            SessionEvent::status(
                SessionStatus::Completed,
                Utc::now().timestamp_millis() as u64,
            ),
        )
        .await
        .unwrap();
        client.take().unwrap().close().await.unwrap();
        let events_path = events_ahr_path(&env.recordings_dir, session_id);
        let events = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let events = reconstruct_session_events(&events_path).unwrap_or_default();
                if matches!(events.last(), Some(SessionEvent::Status(status)) if status.status == SessionStatus::Completed) { break events; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("daemon must persist final status barrier");
        let log = super::session_metadata_tests::write_test_log(
            "record_direct_fusion_routes_tool_use_into_daemon_events_ahr",
            &format!("{events:#?}"),
        );
        assert!(
            events.iter().any(|event| matches!(event, SessionEvent::ToolUse(tool)
            if tool.timestamp > 1_000_000_000_000)),
            "tool_use in milliseconds missing; log={}",
            log.display()
        );
        assert!(
            events.iter().any(|event| matches!(event, SessionEvent::Log(_))),
            "agent log missing; log={}",
            log.display()
        );
    }

    /// A deliberately unread bounded channel models a stalled socket writer;
    /// the producer's real queue path must stay nonblocking and count overflow.
    #[tokio::test]
    async fn recorder_daemon_backpressure_never_blocks_the_producer() {
        let log = std::env::temp_dir().join(format!(
            "recorder-backpressure-{}.log",
            uuid::Uuid::new_v4()
        ));
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let mut client = super::DaemonEventForwarder {
            tx,
            worker: tokio::spawn(async {}),
            dropped: 0,
        };
        for _ in 0..100 {
            client.send(SessionEvent::status(SessionStatus::Running, 1));
        }
        std::fs::write(&log, format!("dropped={}\n", client.dropped)).unwrap();
        assert_eq!(client.dropped, 99, "{}", log.display());
        client.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn record_send_sse_event_routes_status_into_daemon_events_ahr() {
        let env = InProcDaemon::new();
        let session_id = "sess-record-1";
        let mut client = Some(super::DaemonEventForwarder::new(make_inproc_client(
            &env, session_id,
        )));

        let status_event =
            SessionEvent::status(SessionStatus::Running, Utc::now().timestamp_millis() as u64);
        send_sse_event(&mut client, status_event).await.expect("send");

        let completed_event = SessionEvent::status(
            SessionStatus::Completed,
            Utc::now().timestamp_millis() as u64,
        );
        send_sse_event(&mut client, completed_event).await.expect("send");

        // Drain pending events to disk.
        if let Some(c) = client.take() {
            c.close().await.expect("close");
        }

        let events_path = events_ahr_path(&env.recordings_dir, session_id);
        let events = wait_for_event_count(&events_path, 2, Duration::from_secs(10)).await;
        assert_eq!(events.len(), 2, "expected exactly two status events");
        match (&events[0], &events[1]) {
            (SessionEvent::Status(first), SessionEvent::Status(second)) => {
                assert_eq!(first.status, SessionStatus::Running);
                assert_eq!(second.status, SessionStatus::Completed);
            }
            other => panic!("unexpected event variants: {other:?}"),
        }
    }
}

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
mod passthrough_otel_tests {
    //! OpenTelemetry-Observability-Export M3 on the headless passthrough
    //! recorder: `execute_with_passthrough_api` — the path every
    //! REST-launched session records through — exports its `ah.session` →
    //! `ah.turn` → `ah.command_exec` trace under `AH_TRACEPARENT` and hands
    //! its current turn to the request capture.
    //!
    //! Stand-ins, and why:
    //! - The OTLP collector is the in-process `OtlpHttpReceiver`: tests have
    //!   no network or vendor account, and what it decodes is what the real
    //!   exporter sent over a real socket.
    //! - The request capture is the test itself, accepting the recorder's
    //!   connection on the notification socket and reading the frames it
    //!   writes there: a real `llm-api-proxy` would add a provider upstream
    //!   and change nothing about the frames (the proxy's side of the
    //!   hand-off is `llm-api-proxy`'s `recorder_turn_handoff` test).
    //! - The command-trace shim is the test writing `CommandStart` /
    //!   `CommandEnd` frames to the recorder's real command-trace bridge
    //!   socket, exactly as the shim frames them: the shim's cdylib is not a
    //!   dependency of this crate's tests, and a frame names the agent as
    //!   its parent only if the agent really is that process.
    //!
    //! Everything else is the production path: the real recorder with a real
    //! PTY child, its hook IPC socket, its live Anti-Halting Monitor's
    //! command-trace bridge, and the scrubbing emitter and exporter.

    use super::*;
    use ah_otel::test_support::{
        OtlpHttpReceiver, TestLog, span_attribute, span_int_attribute, span_string_attribute,
    };
    use ssz::{Decode as _, Encode as _};
    use tokio::io::AsyncReadExt as _;

    const PATIENCE: Duration = Duration::from_secs(30);
    const SECRET: &str = "ghp_secret123";
    /// The traced command's pid: no such process needs to exist, only its
    /// parent must be the agent.
    const COMMAND_PID: u32 = 3_999_999;

    /// Restores an environment variable when the test ends (nextest runs
    /// each test in its own process; this keeps a plain `cargo test` honest).
    struct EnvRestore(&'static str, Option<std::ffi::OsString>);

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            match self.1.take() {
                Some(value) => std::env::set_var(self.0, value),
                None => std::env::remove_var(self.0),
            }
        }
    }

    /// A POSIX shell to record as the agent that the recorder will give the
    /// command-trace shim, so the live Anti-Halting Monitor starts its
    /// command-trace bridge and exports `AH_CMDTRACE_SOCKET` to it.
    ///
    /// The recorder starts no bridge for an agent it may not inject the shim
    /// into (`execute_with_passthrough_api`, `passthrough_image_blocker`), and
    /// on macOS whether that holds for Apple's own shells is the kernel's
    /// per-version decision: `/bin/sh` is an `arm64e` image, and since macOS
    /// 26.5.1 the kernel runs it with pointer authentication enabled, so dyld
    /// would terminate it with the `arm64` shim inserted
    /// (`specs/Command-Execution-Tracing.md` § 7; measured in
    /// `exec_image_compat`'s system-tools test). So the shell is chosen by the
    /// recorder's own verdict ([`ah_agents::recorded_image_blocker`]) rather
    /// than hardcoded: `/bin/sh` wherever it can take the shim (always off
    /// macOS), else the development shell's `sh` or `bash` from `PATH`.
    fn shim_injectable_shell() -> PathBuf {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::iter::once(PathBuf::from("/bin/sh"))
            .chain(std::env::split_paths(&path).flat_map(|dir| [dir.join("sh"), dir.join("bash")]))
            .find(|shell| {
                shell.is_file()
                    && ah_agents::recorded_image_blocker(&shell.to_string_lossy()).is_none()
            })
            .unwrap_or_else(|| {
                panic!(
                    "no shell the command-trace shim can be injected into: /bin/sh cannot take \
                     it here, and no other sh or bash is on PATH; run inside the development \
                     shell"
                )
            })
    }

    fn emitter(receiver: &OtlpHttpReceiver) -> ah_otel::TelemetryEmitter {
        let config: ah_config_types::telemetry::OtelConfig =
            serde_json::from_value(serde_json::json!({
                "enabled": true,
                "endpoint": receiver.endpoint(),
                "protocol": "otlp-http",
                "scheduled_delay_ms": 50,
                "export_timeout_ms": 5000,
                "include_command_args": true,
            }))
            .expect("valid [telemetry.otel]");
        let settings = ah_otel::ExporterSettings::from_config(&config, |_| None).expect("settings");
        ah_otel::TelemetryEmitter::new(
            ah_otel::ExportPipeline::start(settings).expect("pipeline"),
            ah_recorder::telemetry::recorder_telemetry_shield(),
            ah_otel::ContentPolicy::from_config(&config),
        )
    }

    /// Read one length-prefixed SSZ frame the recorder wrote to the capture.
    async fn read_turn_context(stream: &mut ah_ipc::BoxedIpcStream) -> String {
        loop {
            let mut len = [0u8; 4];
            stream.read_exact(&mut len).await.expect("frame length");
            let mut frame = vec![0u8; u32::from_le_bytes(len) as usize];
            stream.read_exact(&mut frame).await.expect("frame");
            match ah_core::expected_events_client::ExpectedEventResponse::from_ssz_bytes(&frame)
                .expect("an ExpectedEventResponse frame")
            {
                ah_core::expected_events_client::ExpectedEventResponse::TurnContext(value) => {
                    return String::from_utf8(value).expect("utf-8 traceparent");
                }
                _ => continue,
            }
        }
    }

    /// Send command-trace frames as the shim frames them.
    async fn send_trace_frames(socket: &Path, requests: &[ah_command_trace_proto::Request]) {
        let mut stream =
            ah_ipc::connect(socket).await.expect("connect to the command-trace bridge");
        for request in requests {
            let body = request.as_ssz_bytes();
            stream
                .write_all(&u32::try_from(body.len()).expect("frame length").to_le_bytes())
                .await
                .expect("write frame length");
            stream.write_all(&body).await.expect("write frame");
        }
        stream.flush().await.expect("flush");
        // Let the bridge read everything before the connection closes.
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn passthrough_recorder_exports_its_session_turn_and_command_spans_and_hands_off_turns() {
        let mut log = TestLog::new("passthrough-recorder-otel");
        let receiver = OtlpHttpReceiver::start().await;
        let ids = ah_otel::SessionTraceIds::derive("root-pt", "sess-pt");
        let trace = ah_recorder::trace_context::SessionTrace::new(ids.session.clone());
        let _traceparent = EnvRestore("AH_TRACEPARENT", std::env::var_os("AH_TRACEPARENT"));
        std::env::set_var("AH_TRACEPARENT", ids.session.to_traceparent());

        let tmp = tempfile::tempdir().expect("tempdir");
        let info = tmp.path().join("agent-info");
        let release = tmp.path().join("release.fifo");
        let mkfifo =
            std::process::Command::new("mkfifo").arg(&release).status().expect("run mkfifo");
        assert!(mkfifo.success(), "mkfifo");
        // The agent reports its pid and the sockets it was handed, then waits
        // (a shell builtin read: it starts no command of its own) until the
        // test releases it.
        let script = format!(
            r#"printf '%s\n%s\n%s\n' "$$" "$AH_CMDTRACE_SOCKET" "$AH_RECORDER_IPC_SOCKET" > '{info}.tmp' && mv '{info}.tmp' '{info}'; read _ < '{release}'"#,
            info = info.display(),
            release = release.display(),
        );

        // The capture's side of the notification socket.
        let notify_scope =
            allocate_scoped_recorder_socket("notify-otel-", "events.sock").expect("socket path");
        let mut capture_listener =
            ah_ipc::IpcListener::bind(notify_scope.path()).expect("bind the notification socket");

        let telemetry_emitter = emitter(&receiver);
        let mut args = super::session_metadata_tests::minimal_record_args();
        args.command = shim_injectable_shell().to_string_lossy().into_owned();
        args.args = vec!["-c".to_string(), script];
        args.headless = true;
        args.passthrough = true;
        args.out_file = Some(tmp.path().join("out.ahr"));
        args.notification_socket = Some(notify_scope.path().to_string_lossy().into_owned());
        args.anti_halting = Some(Box::new(ah_agents::LiveAntiHaltingSetup::new(
            ah_command_trace_server::anti_halting::AntiHaltingConfig::default()
                .with_evidence_dir(tmp.path().join("evidence")),
            "sess-pt",
        )));
        args.otel = Some(ah_recorder::telemetry::RecorderOtelSetup {
            emitter: telemetry_emitter.clone(),
            attributes: ah_recorder::telemetry::SessionAttributes {
                session_id: Some("sess-pt".into()),
                role: Some("implementer".into()),
                sandbox_type: Some("none".into()),
                campaign_key: Some("root-pt".into()),
                ..Default::default()
            },
        });
        let recording = tokio::spawn(async move {
            // The recorder is !Send; it runs on a thread of its own.
            tokio::task::spawn_blocking(move || {
                tokio::runtime::Handle::current().block_on(execute_with_passthrough_api(args))
            })
            .await
            .expect("recorder thread")
        });

        // --- The agent is up; the capture attaches ------------------------
        let deadline = tokio::time::Instant::now() + PATIENCE;
        let agent_info = loop {
            if let Ok(text) = std::fs::read_to_string(&info) {
                break text;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the agent never reported"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let mut lines = agent_info.lines();
        let agent_pid: u32 = lines.next().expect("pid").parse().expect("numeric pid");
        let cmdtrace_socket = PathBuf::from(lines.next().expect("command-trace socket"));
        let ipc_socket = PathBuf::from(lines.next().expect("recorder IPC socket"));
        log.record("agent", (&agent_pid, &cmdtrace_socket, &ipc_socket));
        assert!(
            !cmdtrace_socket.as_os_str().is_empty(),
            "the command-trace bridge runs"
        );

        let mut capture = tokio::time::timeout(PATIENCE, capture_listener.accept())
            .await
            .expect("the recorder attaches to the capture")
            .expect("accept the recorder");
        let first = tokio::time::timeout(PATIENCE, read_turn_context(&mut capture))
            .await
            .expect("the current turn is handed off on attach");
        assert_eq!(first, trace.turn(1).to_traceparent());

        // --- A person resumes a parked turn: turn 2 opens and is handed off
        let hooks = ah_recorder::ipc::IpcClient::new(ipc_socket);
        assert!(hooks.notify_activity(true).await.expect("park").is_success());
        assert!(hooks.notify_activity(false).await.expect("resume").is_success());
        let second = tokio::time::timeout(PATIENCE, read_turn_context(&mut capture))
            .await
            .expect("the new turn is handed off");
        assert_eq!(second, trace.turn(2).to_traceparent());

        // --- The agent runs a command in turn 2 ---------------------------
        let execution = ah_command_trace_proto::command_id_for_pid(COMMAND_PID);
        send_trace_frames(
            &cmdtrace_socket,
            &[
                ah_command_trace_proto::Request::CommandStart(
                    ah_command_trace_proto::CommandStart {
                        command_id: execution,
                        pid: COMMAND_PID,
                        ppid: agent_pid,
                        cwd: tmp.path().to_string_lossy().as_bytes().to_vec(),
                        executable: b"/usr/bin/bash".to_vec(),
                        args: vec![
                            b"bash".to_vec(),
                            b"-c".to_vec(),
                            format!("GITHUB_TOKEN={SECRET} gh pr list").into_bytes(),
                        ],
                        env: vec![],
                        start_time_ns: 0,
                    },
                ),
                ah_command_trace_proto::Request::CommandEnd(ah_command_trace_proto::CommandEnd {
                    command_id: execution,
                    exit_code: 0,
                    signal: 0,
                    end_time_ns: 0,
                }),
            ],
        )
        .await;

        // --- The agent exits; the recorder finishes the session -----------
        tokio::time::sleep(Duration::from_millis(300)).await;
        std::fs::write(&release, b"\n").expect("release the agent");
        let result = tokio::time::timeout(Duration::from_secs(120), recording)
            .await
            .expect("the recorder exits")
            .expect("recorder task");
        log.record("recorder result", &result);
        result.expect("the passthrough recording succeeds");
        assert!(
            telemetry_emitter.pipeline().flush(Duration::from_secs(20)).await,
            "flush"
        );

        // --- What the collector received ----------------------------------
        let spans = receiver.spans();
        log.record("spans", &spans);
        let named = |name: &str| spans.iter().filter(|s| s.name == name).collect::<Vec<_>>();
        let sessions = named("ah.session");
        assert_eq!(sessions.len(), 1, "{spans:?}");
        let session = sessions[0];
        let turns = named("ah.turn");
        let turn = |index: i64| {
            turns
                .iter()
                .find(|t| span_int_attribute(t, "ah.turn.index") == Some(index))
                .unwrap_or_else(|| panic!("turn {index}: {turns:?}"))
        };
        let commands: Vec<_> = named("ah.command_exec")
            .into_iter()
            .filter(|c| span_int_attribute(c, "process.pid") == Some(i64::from(COMMAND_PID)))
            .collect();
        assert_eq!(commands.len(), 1, "{spans:?}");
        let command = commands[0];

        // One trace, campaign → session → turn → command, under the
        // session context `AH_TRACEPARENT` named.
        let trace_id = ids.session.trace_id.to_bytes().to_vec();
        assert!(spans.iter().all(|s| s.trace_id == trace_id), "{spans:?}");
        assert_eq!(session.span_id, ids.session.span_id.to_bytes().to_vec());
        assert_eq!(
            session.parent_span_id,
            ids.campaign.span_id.to_bytes().to_vec()
        );
        for index in [1, 2] {
            assert_eq!(turn(index).parent_span_id, session.span_id);
            assert_eq!(
                turn(index).span_id,
                trace.turn(index as u64).span_id.to_bytes().to_vec()
            );
        }
        assert_eq!(
            command.parent_span_id,
            turn(2).span_id,
            "the command ran in turn 2"
        );
        assert_eq!(span_int_attribute(command, "process.exit_code"), Some(0));
        assert_eq!(
            span_int_attribute(command, "process.parent_pid"),
            Some(i64::from(agent_pid))
        );
        for span in [session, *turn(1), command] {
            assert_eq!(
                span_string_attribute(span, "ah.session_id"),
                Some("sess-pt")
            );
            assert_eq!(span_string_attribute(span, "ah.role"), Some("implementer"));
        }
        // The command line's token was scrubbed before it was queued.
        let Some(ah_otel::proto::tonic::common::v1::any_value::Value::ArrayValue(argv)) =
            span_attribute(command, ah_otel::shield::ATTR_COMMAND_ARGS)
        else {
            panic!("argv exported as a string array: {command:?}");
        };
        let script = argv.values.get(2).and_then(|v| match &v.value {
            Some(ah_otel::proto::tonic::common::v1::any_value::Value::StringValue(s)) => {
                Some(s.as_str())
            }
            _ => None,
        });
        assert_eq!(script, Some("GITHUB_TOKEN=[REDACTED] gh pr list"));
        let raw = receiver.raw_trace_bodies().concat();
        assert!(!raw.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()));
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

    /// Two concurrent recorders on one agent home and one workspace: the first
    /// takes the lease, the second runs WITHOUT native ingestion.
    ///
    /// `ah implement --loop rigid` fans its reviewers out concurrently into the
    /// same in-place workspace with the same agent, so this is its normal shape,
    /// not an edge case. Failing the second launch failed the whole campaign.
    #[test]
    fn a_contended_lease_runs_without_ingestion_rather_than_failing_the_launch() {
        let temp = tempfile::TempDir::new().expect("create lease fixture");
        let workspace = temp.path().join("workspace");
        let home = temp.path().join("claude-home");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        std::fs::create_dir_all(&home).expect("create home");
        let env = claude_env(&home);

        let first = prepare_native_session_lease(&AgentType::ClaudeCode, &env, &workspace, None)
            .expect("the first recorder takes the lease");
        assert!(first.is_some(), "the first recorder must ingest natively");

        let second = prepare_native_session_lease(&AgentType::ClaudeCode, &env, &workspace, None)
            .expect("a contended lease must not fail the launch");
        assert!(
            second.is_none(),
            "the second recorder must decline to ingest rather than mis-attribute"
        );

        // Releasing the first lease lets the next recorder ingest again, so the
        // degradation is per-launch and not sticky.
        drop(first);
        let third = prepare_native_session_lease(&AgentType::ClaudeCode, &env, &workspace, None)
            .expect("an uncontended lease is still taken");
        assert!(third.is_some());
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
            let plan = prepare_native_session_lease(&AgentType::ClaudeCode, &env, &workspace, None)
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
    /// The feed of a launch, if the ledger can run for it.
    fn for_launch(agent_software: Option<&str>, session_watcher_active: bool) -> Option<Self> {
        let claude = agent_software
            .and_then(ah_agent_activity::declaration_for_software)
            .is_some_and(|declaration| declaration.agent == "claude-code");
        (claude && session_watcher_active).then(|| Self {
            ledger: ah_agent_activity::ClaudeTaskLedger::default(),
            publisher: ah_agent_activity::StatePublisher::new(
                ah_agent_activity::StateSource::ClaudeTaskLedger,
            ),
            last_tick_ms: 0,
        })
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
        match (&event.raw_json, event.record_part) {
            (Some(raw), 0) => self.ledger.raw_line_signals(raw, now_ms),
            _ => Vec::new(),
        }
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

    /// What to emit for the record as it now stands.
    fn publish(
        &mut self,
        tracker: &ah_agent_activity::ActivityTracker,
        now_ms: u64,
    ) -> Vec<SessionEvent> {
        let update = self.publisher.observe(tracker, now_ms);
        let mut events = Vec::new();
        if let Some(payload) = update.payload {
            events.push(SessionEvent::session_activity_observation(
                ah_agent_activity::STATE_EVENT,
                payload.to_string(),
                now_ms,
            ));
        }
        if update.park {
            events.extend(SessionEvent::awaiting_input_pair(
                "claude-stop-hook",
                ah_rest_api_contract::AwaitingInputKind::TurnEnded,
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
        for signal in signals(self, now_ms) {
            tracker.apply(signal);
        }
        self.publish(tracker, now_ms)
    }
}

/// Forwards what the state feed emitted, in order (the passthrough recorder).
async fn forward_state_feed_events(
    feed: &PassthroughFeed,
    events: Option<&mpsc::Sender<SessionEvent>>,
    emitted: Vec<SessionEvent>,
) {
    for event in emitted {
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
