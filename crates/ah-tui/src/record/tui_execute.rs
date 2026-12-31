// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`execute`]: the `ah agent record` recorder that runs its agent under
//! the TUI recorder.
//!
//! Moved out of `record.rs` unchanged to keep it within the
//! repository's file-size limit.

use super::*;

/// Execute the record command
pub async fn execute(deps: TuiDependencies, mut args: RecordArgs) -> Result<()> {
    let terminal_status_sink = args.terminal_status.clone();
    // A runner taking a session over settles its arguments from the hand-off
    // file before anything is written or spawned.
    crate::runner_adopt::apply(&mut args)?;
    // Where the manifest and the agent file go, before anything is written
    // or spawned; removed again when this runner exits.
    let mut runner_files = settle_runner_files(&mut args);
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

    // The session cgroup of the agent this runner starts (Agent Session
    // Supervision §5, M4). Declared after `runner_files`, so it is dropped
    // (the execution's end observed and recorded in the manifest) before the
    // manifest is removed.
    let supervision = args.supervision.settings();
    let mut session_containment = session_containment::RunnerContainment::establish(
        args.session_id.as_deref(),
        args.runner_manifest.as_deref(),
        args.supervision.execution_epoch,
        supervision.heartbeat_interval,
    );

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

    // HD-AREQ6: episodes the recorder before this one left open.
    let abandoned_resumes =
        overload_resume_adoption::left_open(out_file.as_deref(), args.adoption.adopted.is_some());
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
    // The token the launch this recorder wraps presents with its launch
    // prompt (`ah_recorder::ipc::LAUNCH_PROMPT_TOKEN_ENV`): handed to the
    // child through the environment, which `ah agent start` removes before
    // the agent starts, so only that launch can have a prompt typed.
    let launch_prompt_token = uuid::Uuid::new_v4().simple().to_string();
    env::set_var(
        ah_recorder::ipc::LAUNCH_PROMPT_TOKEN_ENV,
        &launch_prompt_token,
    );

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
    pty_config.env_vars.extend(notification_reads_declaration(
        notification_socket_path.as_deref(),
        capture_notification_sink.as_ref().map(|sink| sink.path.as_path()),
        notification_nested,
    ));
    // HD-AREQ7: this recorder resumes, so it declares the turn-hold cap.
    pty_config.env_vars.extend(overload_resume_driver::max_turn_hold_declaration(
        notification_socket_path.is_some() || capture_notification_sink.is_some(),
        notification_nested,
        args.overload_resume.as_ref(),
    ));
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
    // The agent's commands among the traced processes, placed by the
    // Anti-Halting Monitor's rule whether or not the monitor runs: what the
    // shim snapshot trigger and the command spans below work on
    // (`specs/AHR-Event-Fusion.md` § "How the shim identifies top-level
    // executions").
    let (agent_command_tx, _) = broadcast::channel::<AgentCommandEvent>(256);
    let mut agent_command_rx = agent_command_tx.subscribe();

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
                    Some(
                        setup
                            .with_session_events(events_tx)
                            .with_timeline_events(true)
                            .with_agent_host(std::process::id()),
                    ),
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
    let mut cmdtrace_bridge_config = CommandTraceBridgeConfig::new(cmdtrace_socket_path.clone())
        .with_agent_commands(AgentCommandsSetup {
            agent_host_pid: std::process::id(),
            session_id: args.session_id.clone().unwrap_or_default(),
            events: agent_command_tx,
        });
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
    // A protected macOS system binary starts as its drop-in replacement,
    // which takes the shim (`ah_agents::sip_replacement_launch`); a
    // `#!/usr/bin/env` script is started as `env` would start it instead.
    // (`sip_replacement_launch` first: it is `None` off macOS, where the
    // script is then never read for this.)
    let sip_replacement =
        ah_agents::sip_replacement_launch(&args.command, recorded_path.as_deref()).filter(|_| {
            ah_agents::env_script_launch(&args.command, &args.args, recorded_path.as_deref())
                .is_none()
        });
    let image_blocker = ah_agents::recorded_image_blocker_in(
        sip_replacement.as_deref().unwrap_or(&args.command),
        recorded_path.as_deref(),
    );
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
    // The daemon's `PrepareUpgrade` requests (Live-Upgrades "Stop and resume").
    let (tm_prepare_tx, mut tm_prepare_rx) =
        mpsc::unbounded_channel::<ah_core::task_manager_wire::PrepareUpgradePayload>();
    // Channel for follower-driven resize events
    let (session_resize_tx, mut session_resize_rx) = mpsc::unbounded_channel::<(u16, u16)>();
    // Inbound answers for a parked native-TUI question: a human's (M14) or the
    // Manager's, each tagged with who gave it.
    let (tm_answer_tx, mut tm_answer_rx) = mpsc::unbounded_channel::<QuestionAnswer>();
    // `InterruptTurn` from the task manager: type the agent's interrupt keys
    // (`specs/REST-Service/API.md` § Interrupt the Current Turn).
    let (tm_interrupt_tx, mut tm_interrupt_rx) = mpsc::unbounded_channel::<()>();
    // `SendPromptOperation` from the task manager: a delivered message to type
    // at the agent's prompt boundary (`specs/Session-Lifecycle.md` § Unified
    // Delivery), through the TUI injection gate.
    let (tm_prompt_tx, mut tm_prompt_rx) =
        mpsc::unbounded_channel::<ah_core::task_manager_wire::PromptOperationPayload>();
    let interrupt_keys = args
        .agent_software
        .as_deref()
        .and_then(|value| value.parse::<AgentSoftware>().ok())
        .and_then(|software| software.interrupt_keys());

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
    // The gate link, for a launcher child only (`gate::link_env`), whom the
    // command supervisor (the PTY child) starts.
    #[cfg(unix)]
    let gate_link_child = Arc::new(std::sync::atomic::AtomicU32::new(0));
    #[cfg(unix)]
    {
        let depth = ah_recorder::gate_link::LauncherDepth::UnderPtyChild;
        let link = gate::link_env(&ipc_server, &args, depth, &gate_link_child);
        pty_config.env_vars.extend(link);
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
        Some(DaemonEventForwarder::new(
            open_daemon_session_client(&session_id, args.daemon_unreachable_after),
            args.adoption
                .adopted
                .as_ref()
                .and_then(|adopted| adopted.last_emitted_frame_seq),
        ))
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
        prevented_halts: ah_analytics::SessionPreventedHalts::new(
            args.session_id.as_deref().unwrap_or("unknown"),
        ),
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
                use crate::recorder_control_link as link;
                let manifest = args.runner_manifest.as_deref();
                let spool = runner_supervision::report_spool(&supervision, manifest, session_id);
                Some(link::RecorderControlLink::spawn_supervised(
                    link::LinkConfig {
                        socket: PathBuf::from(task_manager_socket),
                        session_id: session_id.clone(),
                        session_socket: args.session_socket.as_ref().map(PathBuf::from),
                        capability,
                        start_offset: 0,
                        initial_size: Some((pty_cols, pty_rows)),
                    },
                    link::InboundRoutes {
                        inject: tm_inject_tx.clone(),
                        signal: tm_signal_tx.clone(),
                        resize: session_resize_tx.clone(),
                        prepare: tm_prepare_tx.clone(),
                        answer: tm_answer_tx.clone(),
                        interrupt: tm_interrupt_tx.clone(),
                        prompt: Some(tm_prompt_tx.clone()),
                    },
                    spool,
                    args.supervision.daemon_sockets(),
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

    // The heartbeats (§3.3).
    let reporter = session_containment.reporter();
    let runner_heartbeats = control_link.as_ref().and_then(|link| link.start_heartbeats(reporter));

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
    // The guard's soft-limit warning is a session fact too (memory_warning.rs).
    let _memory_warning_listener = record_memory_warnings(silence_event_tx.clone());
    // And what it sheds is the loop's to drop (memory_shed.rs).
    let (_memory_shedder, shed_requested) = request_sheds("agent-recorder");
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
    // HD-AREQ6: the overload-resume driver's way to the capture's provider
    // probe, over the notification connection the listener below makes.
    let overload_probe_link = overload_probe::OverloadProbeLink::default();
    // H7 D6: the one overload-resume rule, shared with the silence policy;
    // an episode it closes as exhausted is published on the channel.
    let overload_resume_rule = overload_resume_notices::rule(args.overload_resume.as_ref());
    overload_resume_notices::spawn_exhaustion_alarm(
        &overload_resume_rule,
        args.proxy_silence_notifier.as_ref().map(ProxySilenceNotifierHandle::notifier),
    );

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
        )
        .with_overload_resume(overload_resume_rule.clone());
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
        let overload_probe_link = overload_probe_link.clone();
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
            if let Some(client) = client.as_ref() {
                notification_capture_attached.store(true, Ordering::SeqCst);
                overload_probe_link.attach(client.overload_prober());
            } else {
                warn!("Failed to attach to the request capture's notification socket or sink");
            }

            if let Some(mut client) = client {
                // Deduplicate expected events by tool_use_id
                let mut seen_tool_use_ids = std::collections::HashSet::<String>::new();
                let mut seen_modifying_tool_use_ids = std::collections::HashSet::<String>::new();
                let mut seen_tool_result_ids = std::collections::HashSet::<String>::new();
                // One trip event per tripped ceiling and window epoch.
                let mut budget_trips = BudgetTripDedupe::default();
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
                            for event in session_events_from_rate_limit_absorbed(&data) {
                                let _ = llm_request_event_tx.send(event);
                            }
                        }
                        // HD-AREQ6: a hand-off the proxy delivered, or the
                        // answer that ended its held sequence. Written in
                        // order with the LLM requests; the writer opens the
                        // overload-resume episode when the turn then ends.
                        Ok(ah_core::expected_events_client::ExpectedEventRequest::OverloadHold(data)) => {
                            let _ = llm_request_event_tx.send(session_event_from_overload_hold(&data));
                        }
                        // NI-AREQ3: the main loop records it and applies it
                        // to the session's activity.
                        Ok(ah_core::expected_events_client::ExpectedEventRequest::LoginRejected(data)) => {
                            let _ = llm_request_event_tx.send(session_event_from_login_rejected(&data));
                        }
                        Ok(ah_core::expected_events_client::ExpectedEventRequest::SpendSignal(data)) => {
                            if let Some(event) = session_event_from_spend_signal(&data)
                                .filter(|event| budget_trips.admits(event))
                            {
                                let _ = llm_request_event_tx.send(event);
                            }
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
                args.resume_native_session.as_deref(),
            )?
            .map(|plan| listing_recorded_native_sessions(plan, &args))
            .map(|plan| plan.continuing_launch(ah_agents::launch_resume(agent_type, &args.args)))
            .map(|plan| plan.forking_launch(launch_fork_of(&args, agent_type))),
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
        // A protected system binary the shim is injected into starts as its
        // drop-in replacement (`sip_replacement` above).
        None => inject_command_trace_shim
            .then(|| {
                ah_agents::env_script_launch(&args.command, &args.args, recorded_path.as_deref())
            })
            .flatten()
            .map_or_else(
                || match sip_replacement.clone().filter(|_| inject_command_trace_shim) {
                    Some(replacement) => (replacement, args.args.clone()),
                    None => (args.command.clone(), args.args.clone()),
                },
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

    // The channel through which this recorder asks the supervisor to stop
    // (`ah_proc_contain::command_supervisor::StopChannel`): Darwin can report
    // a stop signal that waited as sent by another process, so the signal's
    // sender alone could drop the stop. Without one (no private FIFO could be
    // made) the supervisor still reads the sender.
    #[cfg(unix)]
    let supervisor_stop = match ah_proc_contain::command_supervisor::StopChannel::new() {
        Ok(channel) => {
            let (key, path) = channel.env();
            match path.to_str() {
                Some(path) => {
                    pty_config.env_vars.push((key.to_owned(), path.to_owned()));
                    Some(channel)
                }
                None => {
                    warn!(path = %path.display(), "Supervisor stop channel path is not UTF-8; not using it");
                    None
                }
            }
        }
        Err(error) => {
            warn!(%error, "Could not make the supervisor stop channel; the supervisor reads signal senders");
            None
        }
    };

    // A one-shot recorded launch fed from a pipe gives the agent that pipe
    // itself (specs/CLI/direct-launchers.md § "One-shot launches fail
    // fast"): a caller such as a warm one-shot session writes its questions
    // there. portable-pty would close it on the way to the PTY child, so it
    // is offered on a private socket the supervisor takes it from
    // (`ah_proc_contain::stdin_handoff`). Which launches qualify is
    // [`stdin_is_handed_to_the_agent`].
    #[cfg(unix)]
    {
        use std::os::fd::AsFd as _;
        let stdin = std::io::stdin();
        if stdin_is_handed_to_the_agent(
            args.one_shot_agent.is_some(),
            args.non_interactive,
            ah_proc_contain::stdin_handoff::is_a_stream_from_a_caller(stdin.as_fd()),
        ) {
            let address = ah_proc_contain::stdin_handoff::offer(stdin.as_fd())
                .context("offer the recorded launch's piped standard input to its agent")?;
            match address.to_str() {
                Some(address) => pty_config.env_vars.push((
                    ah_proc_contain::stdin_handoff::STDIN_HANDOFF_ENV.to_owned(),
                    address.to_owned(),
                )),
                None => anyhow::bail!(
                    "the recorded launch's standard input socket path is not UTF-8: {}",
                    address.display()
                ),
            }
        }
    }

    // The baseline of the session cgroup is taken, and recorded, before the
    // agent starts; the PTY child joins the cgroup before it executes.
    pty_config.session_cgroup_join = session_containment.prepare();

    // Spawn command in PTY
    let (mut recorder, rx) = PtyRecorder::spawn(&spawn_command, &spawn_args, pty_config.clone())
        .context(if cfg!(unix) {
            "Failed to spawn command supervisor re-exec in PTY"
        } else {
            "Failed to spawn command in PTY"
        })?;
    #[cfg(unix)]
    if let Some(pid) = recorder.child_pid() {
        gate_link_child.store(pid, std::sync::atomic::Ordering::SeqCst);
    }
    session_containment.adopt(recorder.child_pid());

    info!("Command spawned, starting capture");

    // Whether the recorded program has turned bracketed paste on, published by
    // the main loop while `--initial-input` waits for it (see
    // `wait_until_ready_for_typed_input`).
    let mut initial_input_paste_mode: Option<tokio::sync::watch::Sender<bool>> = None;
    if let Some(bytes) = initial_input {
        let inject_tx = tm_inject_tx.clone();
        let input_mode = recorder.input_mode_probe();
        let (paste_mode_tx, paste_mode_rx) = tokio::sync::watch::channel(false);
        initial_input_paste_mode = Some(paste_mode_tx);
        tokio::spawn(async move {
            wait_until_ready_for_typed_input(&input_mode, paste_mode_rx, INITIAL_INPUT_READY_LIMIT)
                .await;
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

    // The recorded process (the command supervisor on Unix), for the trace
    // log: which traced processes are the agent's commands is the
    // agent-commands feed's to say.
    let agent_pid = recorder.child_pid();
    debug!(agent_pid = ?agent_pid, "Recorded process PID");
    // OpenTelemetry (M7): while the session exports, sample the recorded
    // process's tree (the agent and everything it runs) on a thread of its
    // own, off this PTY loop, for `ah.session.cpu.utilization` and
    // `ah.session.io.bytes`. Declared after `recorder_telemetry`, so on an
    // early return it is dropped — its last window emitted — first.
    let mut resource_sampler =
        recorder_telemetry.as_ref().zip(agent_pid).and_then(|(telemetry, pid)| {
            ah_recorder::resource_sampler::ResourceSampler::for_session(telemetry, pid)
        });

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

    // Spawn the command trace forwarding task. Only the agent's commands
    // (`agent_command_rx`: a command-string shell the agent starts, as the
    // Anti-Halting Monitor defines a command) trigger snapshots — not the
    // agent itself or its launch plumbing, nor what a command runs (git
    // internals, node workers, etc.).
    //
    // TODO: Add a has_changes check to skip snapshots when the workspace is
    // clean. AgentHarborFS can track dirty state internally (cheapest). Git needs
    // `git diff-index --quiet HEAD`. Benchmark in fs-snapshots E2E tests.
    let cmdtrace_telemetry = recorder_telemetry.clone();
    tokio::spawn(async move {
        let mut direct_children = AgentCommandTracker::default();
        let mut snapshot_gate = ShimSnapshotGate::default();
        let (mut trace_open, mut commands_open) = (true, true);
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
            // Both sources, until both have closed: the agent's commands, and
            // every traced event (for file writes).
            let received = tokio::select! {
                received = agent_command_rx.recv(), if commands_open => match received {
                    Ok(event) => {
                        if let Some(telemetry) = cmdtrace_telemetry.as_ref() {
                            trace_agent_command(telemetry, &event);
                        }
                        match event {
                            AgentCommandEvent::Started(event) | AgentCommandEvent::Ended(event) => {
                                Ok(event)
                            }
                            AgentCommandEvent::Released { execution_id, pid } => {
                                direct_children.release(&execution_id, pid);
                                write_trace(&format!(
                                    "RELEASED pid={} id={} (it launches the agent)",
                                    pid, execution_id
                                ));
                                continue;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        commands_open = false;
                        continue;
                    }
                    Err(error) => Err(error),
                },
                received = cmdtrace_event_rx.recv(), if trace_open => match received {
                    // A process the agent-commands feed does not report is
                    // not one of the agent's commands.
                    Ok(CoreSessionEvent::CommandStart {
                        pid,
                        parent_pid,
                        executable,
                        ..
                    }) => {
                        write_trace(&format!(
                            "START exe={} pid={} ppid={:?} direct=false",
                            executable, pid, parent_pid
                        ));
                        continue;
                    }
                    Ok(CoreSessionEvent::CommandEnd { .. }) => continue,
                    Err(broadcast::error::RecvError::Closed) => {
                        trace_open = false;
                        continue;
                    }
                    other => other,
                },
                else => {
                    debug!("Command trace event channels closed");
                    break;
                }
            };
            if !shim_snapshot_triggers && received.is_ok() {
                // The shim runs only for the live Anti-Halting Monitor (which
                // the bridge feeds directly); its events trigger no snapshots.
                continue;
            }
            match received {
                // One of the agent's commands started (the trace log still
                // says `direct=true`, which its readers parse).
                Ok(CoreSessionEvent::CommandStart {
                    execution_id,
                    parent_pid,
                    pid,
                    executable,
                    ..
                }) => {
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
                            "Tracking one of the agent's commands"
                        );
                    } else {
                        write_trace(&format!(
                            "START exe={} pid={} id={} SKIPPED(duplicate_start)",
                            executable, pid, execution_id
                        ));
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
                // Closed channels were handled where they were received.
                Err(broadcast::error::RecvError::Closed) => {}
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
        TerminalState::new_with_scrollback(pty_rows, pty_cols, ah_recorder::LIVE_SCROLLBACK_LINES),
    ));
    let mut activity_viewer_config: Option<ViewerConfig> = None;

    // Extract the PTY writer for direct use
    let pty_writer = recorder.take_writer();
    debug!("Extracted PTY writer: {}", pty_writer.is_some());
    // How much input waits for the agent: the live viewer's footer reports it.
    let pty_input_status = recorder.input_status();

    // Create recording session
    let pty_backlog = recorder.backlog();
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
    // HD-AREQ6: the overload-resume rule runs under the launcher's
    // `[anti_halting.overload_resume]`, set before any session event is
    // written through it.
    session.set_overload_resume(overload_resume_rule);
    session.attach_backlog(pty_backlog);
    #[cfg(unix)]
    if let Some(channel) = supervisor_stop {
        session.set_supervisor_stop_channel(channel);
    }
    debug!("RecordingSession created");
    // The upgrade driver counts every write to the agent's PTY (the input rule
    // of Live-Upgrades "Stop and resume", step 2).
    let handover_context =
        crate::runner_handover::HandoverContext::from_args(&args, (outer_cols, outer_rows));
    let stop_refusal = stop_refusal_for(
        handover_context.as_ref(),
        &crate::runner_handover::HostFacts {
            // A recorder that draws its viewer is the viewer: nothing replaces it.
            embedded_viewer: !args.headless,
            private_session_socket: _own_session_socket.is_some(),
        },
    );
    let mut upgrade_runner = upgrade_runner_for(&args, stop_refusal);
    if let Some(runner) = &upgrade_runner {
        session.set_input_gate(runner.gate());
    }
    // The stop of an agent upgrade, once it has begun: the plan, and when the
    // agent's tree is retired if it has not quit.
    let mut native_stop: Option<crate::runner_handover::StopPlan> = None;
    let mut native_pending: Option<NativePendingStop> = None;
    let mut quit_deadline: Option<tokio::time::Instant> = None;
    // A request to end the session arrived: a runner that has not confirmed
    // its resume then ends the session normally instead of standing down.
    let mut stand_down_cancelled = false;
    // Asked by the old runner to stand down (`SIGUSR1`): the agent's tree is
    // being retired and its exit is the failed resume.
    let mut standing_down = false;
    // A runner that adopted a session confirms the resume of its agent.
    let mut resume_watch: Option<ResumeWatch> = args
        .adoption
        .adopted
        .as_ref()
        .zip(handover_context.as_ref())
        .and_then(|(_, context)| {
            let manifest = args.runner_manifest.clone()?;
            let state_dir = context.predecessor_state_dir();
            let starts_turn_itself = args
                .agent_software
                .as_deref()
                .and_then(ah_agent_activity::declaration_for_software)
                .is_some_and(|declaration| {
                    matches!(
                        declaration.resume_behavior,
                        ah_agent_activity::Measured::Measured(behavior)
                            if behavior.turn_after_checkpoint
                    )
                });
            Some(ResumeWatch {
                confirmer: crate::runner_handover::ResumeConfirmer::new(starts_turn_itself),
                manifest,
                from: captured_agent_version(&state_dir)
                    .unwrap_or_else(|| crate::runner_upgrade::UNKNOWN_VERSION.to_string()),
                state_dir,
                session_id: context.session_id.clone(),
                rollback_reason: args
                    .adoption
                    .adopted
                    .as_ref()
                    .and_then(|adopted| adopted.rollback_reason.clone()),
            })
        });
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
    // Notified whenever `session_watcher_stop` is set, so native-session
    // discovery learns it without polling the flag (AHR-Event-Fusion.md
    // § "Tail wakeups").
    let session_watcher_stop_notice = std::sync::Arc::new(tokio::sync::Notify::new());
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
    let mut state_feed = SessionStateFeed::for_launch(
        args.agent_software.as_deref(),
        session_watcher_plan
            .as_ref()
            .map(ah_agents::NativeSessionWatchPlan::main_transcript_followed),
        args.adoption
            .adopted
            .as_ref()
            .and_then(|adopted| adopted.ledger_rebuild.as_ref()),
    );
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
    let recorded_declaration = args
        .agent_software
        .as_deref()
        .and_then(ah_agent_activity::declaration_for_software);
    // LU-M5: the checkpoint the daemon can query, published on every change.
    let mut checkpoint_publisher = ah_agent_activity::CheckpointPublisher::new();
    let mut snapshot_publisher = ah_agent_activity::SnapshotPublisher::new();
    // RA-M4: the look at the record is due when the screen settled after output,
    // when the record changed, and at the checkpoint's heartbeat; it is not a timer.
    let mut checkpoint_schedule = crate::checkpoint_schedule::CheckpointSchedule::new();
    // M11: the watched agent's own wording for a command it left running in
    // the background, read in its results only (none without a watcher).
    let mut background_launches = recorder_watcher_agent_type
        .as_ref()
        .map(ah_agents::AgentBackgroundLaunches::for_agent)
        .unwrap_or_default();
    let mut native_attribution = NativeAttributionRecorder::new(
        session_watcher_plan.as_ref(),
        session_watcher_active && recorder_watcher_agent_type.is_some(),
    );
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
                session_watcher_plan
                    .with_agent_pid(agent_pid)
                    // The daemon this recording records to watches its
                    // native session roots for it (AHR-Event-Fusion.md
                    // § "Discovery wakeups through the daemon").
                    .with_native_watch_sockets(
                        args.supervision.native_watch_sockets(args.task_manager_socket.as_deref()),
                    )
                    .with_stop_notice(Some(session_watcher_stop_notice.clone())),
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
    // Agent Harbor's own input, held while the agent shows a data-consent
    // dialog (`own_input`).
    let mut own_input =
        own_input::OwnInput::new(Duration::from_millis(initial_input_submit_delay_ms));
    // Whether a fresh settle boundary is pending (PTY output arrived and has not
    // yet been fed to the question pipe as a settled screen). Set on every
    // `PtyEvent::Data`; cleared once the settle debounce fires.
    let mut question_settle_pending = false;
    // Debounce window after the last PTY output before the screen is considered
    // settled enough to run question detection.
    const QUESTION_SETTLE_DEBOUNCE: std::time::Duration = own_input::SCREEN_SETTLE;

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
    // The native session ids the live view's lineage total was last resolved
    // for (LRC-AREQ2); resolved again when the agent reports another.
    let mut lineage_resolved_for: Option<std::collections::BTreeSet<String>> = None;
    let mut viewer_setup = if !args.headless {
        info!("Setting up live viewer");

        // Create viewer configuration (viewer gets full terminal size)
        let viewer_config = ViewerConfig {
            terminal_cols: outer_cols,
            terminal_rows: outer_rows,
            scrollback: ah_recorder::LIVE_SCROLLBACK_LINES, // Match the terminal state scrollback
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
            crate::live_relay::LiveRelay::start(pty_input_status.clone(), args.session_id.clone());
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
        // The workspace tools behind leader `t`, `g` and `e`
        // (`specs/TUI-PRD.md` § Task Window and Workspace Tools, TWT-AREQ2):
        // `[workspace-tools]`, each tool run through `ah session run` in this
        // session, opened in the multiplexer this pane runs in (or hosted by
        // the viewer without one). The workspace is the post-record viewer's
        // (`recorded_session_workspace`: `--repo`, else the working
        // directory); a recording with no session id gets a port that
        // reports every tool not configured.
        switchable.set_workspace_tools(crate::workspace_tools::workspace_tools_for_session(
            &deps.settings,
            args.session_id.as_deref(),
            crate::workspace_tools::recorded_session_workspace(args.repo.as_deref()),
        ));
        // The status row's gutter matches the agent's own rows and its
        // changes segment follows the launch's snapshot mode
        // (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ1, SVSB-AREQ5).
        let facts = recorded_status_row_facts(&args);
        switchable.set_status_row_agent(facts.agent_software);
        // A built-in indicator the agent already shows on its own screen is
        // hidden from the native row (SVSB-AREQ16, ACM-AREQ2).
        switchable.set_agent_screen_facts(facts.agent_screen_facts);
        // A contributed status row widget's plugin is told the recorded
        // session (`specs/Plugin-Framework.md` § Per-viewer slot content).
        switchable.set_viewed_session(args.session_id.clone());
        switchable.set_fs_snapshot_mode(facts.fs_snapshot_mode);
        // The version item and the version popup (SVSB-AREQ12): the `ah`
        // binary's version, this process's daemon, and the agent CLI's
        // version the launcher probed.
        switchable.set_version_sources(crate::view_model::version_popup::VersionSources {
            local: args
                .ah_version
                .as_deref()
                .map(crate::view_model::version_popup::LocalVersion::from_version_line),
            daemon_pid_file: None,
            agent_software: facts.agent_software,
            agent_version: args.agent_version.clone(),
            agent_pending: false,
            replay: false,
        });
        if let Some(source) = crate::local_context_source::breakdown_source_for_recording(
            args.session_id.as_deref(),
            args.remote_usage.as_ref(),
        ) {
            switchable.set_context_source(source);
        }
        // The runway segment and the account popup (SVSB-AREQ7): the hub of
        // a remote-proxy launch serves the session's account. A local
        // capture has no hub, so the row shows no runway and the popup is not
        // offered.
        if let Some(source) = args
            .remote_usage
            .as_ref()
            .zip(args.session_id.as_deref())
            .and_then(|(feed, session_id)| feed.0.account_source(session_id.to_string()))
        {
            switchable.set_account_source(source);
        }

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
    // This recorder handles the stop signals from here on: take them over
    // from the launch, which handled them from before it registered the
    // session row (G5). Released only now, so no stop signal in between has
    // its default action and leaves the row `running`.
    args.stop_signal_handover.release().await;
    // The old runner's request to stand down (`SIGUSR1`): only a runner that
    // adopted a session reads it, so a plain runner keeps the default
    // disposition.
    #[cfg(unix)]
    let mut sigusr1 = if args.adoption.adopted.is_some() {
        Some(
            signal::unix::signal(signal::unix::SignalKind::user_defined1())
                .context("Failed to set up the stand-down (SIGUSR1) handler")?,
        )
    } else {
        None
    };
    // On Windows, SIGHUP doesn't exist. Use a channel that never sends
    // so the select! branch compiles but never fires.
    #[cfg(windows)]
    let (_sighup_tx, mut sighup) = tokio::sync::mpsc::channel::<()>(1);
    #[cfg(not(unix))]
    let (_sigint_tx, mut sigint) = tokio::sync::mpsc::unbounded_channel::<()>();
    #[cfg(not(unix))]
    let (_sigterm_tx, mut sigterm) = tokio::sync::mpsc::unbounded_channel::<()>();
    #[cfg(not(unix))]
    let mut sigusr1: Option<tokio::sync::mpsc::UnboundedReceiver<()>> = None;

    debug!("Signal handling set up");

    // Main event loop - process events sequentially through unified pipeline
    let mut exited = false;
    // The agent ended as the hand-over of an upgrade (`native_stop`).
    let mut handed_over = false;
    let mut process_exit_code: Option<u32> = None;
    // Set when the user explicitly closes the recorder (ESC after the agent
    // exited, or `keys:close-session-to-dashboard`). Skips the post-recording activity UI
    // and frame scrollback dump since the user wants to leave immediately.
    let mut esc_exit_requested = false;
    // A task-manager Stop is an explicit cancellation request: the signal
    // that asked for it, the first one when the stop escalated (`SIGTERM`,
    // then `SIGKILL`). The recorded child's own exit code is still what the
    // emitted lifecycle event carries; the recorder itself reports the run
    // interrupted with the stop signal's conventional code (`128 + N`,
    // [`RequestedStopExit`]).
    let mut task_manager_stop_signal: Option<u32> = None;
    // Why this recorder ended its agent, if it did: the terminal status it
    // emits reads it (`settle_terminal_status`, NI-OD5).
    let mut recorder_stop: Option<RecorderStop> = None;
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
    // The tick is armed only while the pipe `needs_settle` (bytes or a resize since
    // its last settle, or a question parked): an idle session neither wakes for it
    // nor replays the window (RA-M4).
    let mut question_safety_tick = tokio::time::interval(std::time::Duration::from_millis(500));
    question_safety_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // FM1: the step that flushes fusion items whose correlation counterpart
    // never arrived (only meaningful when the session-file watcher is active),
    // and drives the state feed, the Codex turn settle and the attribution
    // log. Once a second while anything may be pending, every few seconds
    // otherwise (RA-M4, `fusion_schedule`).
    let mut fusion_schedule =
        crate::fusion_schedule::FusionSchedule::new(std::time::Instant::now());
    // The last wake was one of the loop's own timers, not an event.
    let mut quiet_wake = false;

    // Agent Notification Channel M6: TUI injection. Armed by the launch's
    // decision (IPC `TuiInjection`), it types the session's queued events into
    // the agent's input at its prompt boundary; until then, and when declined,
    // it only passes operator input through.
    let mut tui_injection = crate::notification_inject::TuiInjectionHost::default();
    let mut tui_offer_tick = tokio::time::interval(crate::notification_inject::OFFER_INTERVAL);
    tui_offer_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut initial_input_tick = tokio::time::interval(Duration::from_millis(50));
    initial_input_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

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
    // RA-M4b: an idle loop beats nothing (the watchdog counts only a loop that
    // runs). The notice is looked at once a second while a notice is shown or
    // input the agent has not taken is held, and every 250 ms while output
    // is held.
    let mut relay_tick = tokio::time::interval(crate::live_relay::RELAY_BEAT_IDLE);
    relay_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut relay_busy_tick = tokio::time::interval(crate::live_relay::RELAY_TICK);
    relay_busy_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // The runway segment's countdown and the hub's account limits
    // (SVSB-AREQ7): a tick asks the hub when its answer is due and redraws
    // the row when an answer arrived or the countdown's minute changed.
    // RA-M4b: no timer of its own. The loop sleeps to the model's next look
    // (the poll's deadline or the countdown's minute) and wakes on an answer.

    // Pumps the panes of workspace tools the live viewer hosts itself.
    let mut hosted_view_tick = tokio::time::interval(std::time::Duration::from_millis(30));
    hosted_view_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // Main event loop - handle PTY events, IPC events, and user input. Re-render only
    // when something happened that could have changed what we display.
    let mut agent_event_idx: u32 = 1;
    // Rule 3's attribution decisions, to the recording only; a recording
    // without native ingestion writes its one decision now.
    let initial_attribution = native_attribution.take_events();
    emit_state_feed_events(
        &session,
        &mut agent_event_idx,
        &mut daemon_client,
        initial_attribution,
    );
    for closed in &abandoned_resumes {
        record_overload_resume_event(&session, &mut daemon_client, closed, &mut agent_event_idx);
    }
    // The last cache report recorded; a repeat of it is not recorded again.
    let mut last_cache_report: Option<ah_rest_api_contract::SessionAgentCacheReportEvent> = None;
    let mut last_session_report: Option<ah_rest_api_contract::SessionAgentSessionReportEvent> =
        None;
    let mut snapshot_failures = ah_recorder::ipc::SnapshotFailures::default();
    // Whether the agent was launched to resume an earlier conversation
    // (stamped on its session reports, LRC-AREQ2's lineage).
    let launch_resumes = crate::lineage::launch_resumes_a_session(&args.command, &args.args);
    // The native session ids the agent's session-file headers named,
    // reported once each.
    let mut header_native_ids: std::collections::BTreeSet<Vec<u8>> =
        std::collections::BTreeSet::new();
    // LRC-AREQ2: a launch whose own arguments name the session it continues
    // (`codex resume <uuid>`, `opencode --session <id>`) reports that id now,
    // marked as coming from the launch arguments, before the agent writes to
    // the session (the watcher follows it from then on, and does not report
    // its header again).
    if let Some(report) = crate::lineage::agent_session_report_from_launch(
        &args.command,
        &args.args,
        u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0),
    ) {
        header_native_ids.insert(report.native_session_id.clone());
        let event = SessionEvent::AgentSessionReport(report);
        if let Err(error) =
            write_session_event_record(&session, &event, agent_event_idx, EVENT_TAG_SESSION_INFO)
        {
            warn!(%error, "Failed to record the session the launch continues");
        }
        agent_event_idx = agent_event_idx.saturating_add(1);
        if let Err(error) = send_sse_event(&mut daemon_client, event).await {
            warn!(%error, "Failed to send the session the launch continues");
        }
    }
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
    // Each transcript record tells the hub's feed of a request (see
    // `spawn_remote_usage_feed`).
    let local_requests = transcript_usage_agent.then(crate::live_usage_feed::LocalRequests::new);
    let mut remote_usage_rx = spawn_remote_usage_feed(
        args.remote_usage.as_ref(),
        args.session_id.as_deref(),
        local_requests.clone(),
    );
    // Whether the hub's feed delivered a record (the drain's idle wait).
    let mut remote_usage_delivered = false;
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
    let mut tm_interrupt_open = true;
    let mut tm_signal_open = true;
    let mut session_resize_open = true;
    let mut silence_event_open = true;
    let mut llm_request_event_open = true;
    let mut cmdtrace_snapshot_open = true;
    // The keys of the terminal-input burst being handled, written to the
    // agent together (§4.1 "Input keeps the pieces the terminal sent").
    let mut key_burst = OperatorKeyBurst::default();
    // Output arrives faster than a full-screen render is worth drawing: frames
    // are drawn at most once per `LIVE_FRAME_INTERVAL`, whatever has arrived
    // by then, and the loop spends the time between them on the next events.
    let mut frame_pacer = crate::frame_pacer::FramePacer::new(LIVE_FRAME_INTERVAL);
    // HD-AREQ6: the overload-resume episodes of this session, driven from
    // this loop: the schedule's wakes, the provider probe, the prompt typed
    // as Agent Harbor's input, and the human-input and session-end stops
    // (`overload_resume_driver`).
    let mut overload_resume = overload_resume_driver::OverloadResumeDriver::new(
        session.overload_resume().clone(),
        overload_probe_link.clone(),
        Duration::from_millis(initial_input_submit_delay_ms),
    );
    'relay: loop {
        trace!("Main loop tick start");
        if !std::mem::take(&mut quiet_wake) {
            fusion_schedule.event(std::time::Instant::now());
        }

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
            native_cancel_handover(
                handover_context.as_ref(),
                &mut native_pending,
                &mut native_stop,
                &mut quit_deadline,
                &mut stand_down_cancelled,
            );
            force_recorded_child_termination(&mut session, agent_pid, true);
            break;
        }

        // HD-AREQ6: input a human typed (the last round's arm stamped the
        // attended clock) ends an open overload-resume episode.
        if let Some(closed) = overload_resume.observe_attention(
            attended_at_ns.load(Ordering::Acquire),
            overload_resume_driver::now_ms(),
        ) {
            record_overload_resume_event(
                &session,
                &mut daemon_client,
                &closed,
                &mut agent_event_idx,
            );
        }

        // Handle all events in unified tokio select (truly event-driven). The
        // flush sleep follows the current block's first-record timestamp, so its
        // latency is independent of recorder startup or earlier idle periods.
        let recording_flush_deadline = session.recording_flush_deadline();
        // Answers for delivered prompts go up the control link as soon as
        // any arm of the previous pass produced them.
        send_prompt_acks(&mut tui_injection, control_link.as_ref());
        // A launch prompt that was not typed says so on the session's status
        // row (`specs/Configuration.md` § "The launch prompt of an
        // `assembly` launch"), until the person submits something.
        // So do keys of theirs and a paste that a data-consent dialog kept back
        // (`specs/Agent-Question-Automation.md` § Data-Consent Dialogs).
        if let Some((switchable, _, _)) = viewer_setup.as_mut() {
            if switchable.set_launch_prompt_notice(tui_injection.status_notice().as_deref()) {
                needs_redraw = true;
            }
        }
        // Operator input held while a prompt's submit was confirmed, when a
        // turn start confirmed it.
        let released = tui_injection.take_released_input();
        if !released.is_empty() {
            write_operator_input(
                &mut session,
                &mut tui_injection,
                &attended_at_ns,
                OperatorInputSource::Human,
                &released,
            );
        }
        let tui_submit_due = tui_injection.submit_due();
        let tui_verify_due = tui_injection.verify_due();
        // While the relay defers a frame for a terminal still taking the last
        // one, the `drained` arm brings the loop back instead: waking it each
        // interval would only have the frame deferred again. Once the
        // terminal has drained, the timer runs again (the `drained` wake-up
        // may have come before the frame fell due).
        let frame_due_at = frame_pacer.due_at().filter(|_| {
            !live_relay
                .as_ref()
                .is_some_and(|relay| relay.redraw_deferred() && relay.terminal_busy())
        });
        let checkpoint_due = {
            let now = std::time::Instant::now();
            let now_ms = chrono::Utc::now().timestamp_millis() as u64;
            checkpoint_schedule.next_look(
                activity.record(),
                question_pipe.as_ref().is_some_and(|pipe| pipe.is_parked()),
                Duration::from_millis(
                    checkpoint_publisher.heartbeat_due_ms().saturating_sub(now_ms),
                ),
                // The look also drives the upgrade, the hand-over and the resume
                // watch, each on its own clock: while one runs, look every second.
                upgrade_runner.as_ref().is_some_and(|runner| runner.needs_ticks())
                    || native_stop.is_some()
                    || native_pending.is_some()
                    || resume_watch.is_some(),
                now,
            )
        };
        // The account row: a floor keeps a model that keeps answering "now"
        // from spinning the loop.
        let account_due = viewer_setup.as_ref().and_then(|(s, _, _)| {
            s.account_next_look()
                .map(|d| std::time::Instant::now() + d.max(std::time::Duration::from_millis(100)))
        });
        let account_answers = viewer_setup.as_ref().map(|(s, _, _)| s.account_answers());
        let fusion_due = session_watcher_active.then(|| {
            fusion_schedule.next_look(
                std::time::Instant::now(),
                activity.next_deadline().is_some(),
                use_settle_heuristic.then(|| turn_settle.deadline()).flatten(),
            )
        });
        // From here the loop waits for an event: the watchdog stops counting
        // its silence until a branch starts (`unparked_select!`).
        let relay_unpark = live_relay.as_ref().map(crate::live_relay::LiveRelay::unparker);
        if let Some(relay) = &live_relay {
            relay.park();
        }
        unparked_select! { relay_unpark;
                    // A frame is owed and its interval has passed: the loop
                    // comes back round and draws it.
                    _ = async {
                        match frame_due_at {
                            Some(at) => tokio::time::sleep_until(at.into()).await,
                            None => future::pending::<()>().await,
                        }
                    } => {}
                    _ = async {
                        match recording_flush_deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                            None => future::pending::<()>().await,
                        }
                    } => {
                        // The recorder's own flush of what an earlier wake appended.
                        quiet_wake = true;
                        if let Err(error) = session.flush_recording_if_due() {
                            error!(%error, "Failed to flush due AHR recording block");
                        }
                    }
                    // The old runner asks this runner to stand down.
                    _ = async {
                        match sigusr1.as_mut() {
                            Some(stream) => {
                                stream.recv().await;
                            }
                            None => future::pending::<()>().await,
                        }
                    } => {
                        if resume_watch.is_some() && !stand_down_cancelled {
                            info!("asked to stand down before the resume was confirmed; retiring the agent");
                            standing_down = true;
                            quit_deadline = Some(tokio::time::Instant::now());
                        } else {
                            debug!("a request to stand down arrived when it could not apply; ignored");
                        }
                    }
                    _ = sigterm.recv() => {
                        info!(agent_pid = ?agent_pid, "Received SIGTERM; terminating recorded process tree");
                        native_cancel_handover(
                        handover_context.as_ref(),
                        &mut native_pending,
                        &mut native_stop,
                        &mut quit_deadline,
                        &mut stand_down_cancelled,
        );
                        recorder_stop.get_or_insert(RecorderStop::for_lifecycle_reason("SIGTERM"));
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
                                                && !switchable.analytics_open()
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
                                            // `Esc` closes an open Session Analytics view
                                            // and nothing more (SVSB § "Open analytics in
                                            // the recorder and the viewers").
                                            && !switchable.analytics_open()
                                            // ...and an open status-row popup
                                            // takes `Esc` to close itself.
                                            && switchable.status_popup().is_none()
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
                                                native_cancel_handover(
                        handover_context.as_ref(),
                        &mut native_pending,
                        &mut native_stop,
                        &mut quit_deadline,
                        &mut stand_down_cancelled,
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
                                        // An open status-row popup drops a paste
                                        // (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ11),
                                        // the command palette's search takes one, and one
                                        // after the leader is discarded
                                        // (`specs/ah-agent-record.md` §6.0.5).
                                        let taken_by_leader = switchable.handle_live_paste(&text);
                                        let activity_shown = switchable.active().is_activity();
                                        let view_model = switchable.native_mut();
                                        if taken_by_leader {
                                            debug!("Paste taken by a status-row popup, the command palette or leader mode");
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
                                        // A tool the viewer hosts follows the
                                        // terminal too (no-op without one).
                                        switchable.resize_interactive_panes(width, height);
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
                                                        scrollback: ah_recorder::LIVE_SCROLLBACK_LINES,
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
                    // `--initial-input` waits for the program to turn bracketed
                    // paste on; tell it, from the screen this loop maintains.
                    _ = initial_input_tick.tick(), if initial_input_paste_mode.is_some() => {
                        if let Some(paste_mode) = &initial_input_paste_mode {
                            if paste_mode.is_closed() {
                                initial_input_paste_mode = None;
                            } else if session.term_features().bracketed_paste_2004 {
                                let _ = paste_mode.send(true);
                                initial_input_paste_mode = None;
                            }
                        }
                    }
                    // TUI injection (Agent Notification Channel M6): while the gate is
                    // open, offer the injector a chance to deliver. Polled while the
                    // queue may hold something unoffered or the daemon holds no wait
                    // for it (RA-M4).
                    _ = tui_offer_tick.tick(), if tui_injection.needs_offer_ticks() => {
                        // A delivered prompt goes first; the offer waits while
                        // one does (`TuiInjectionHost::maybe_offer`).
                        let screen = || tui_injection_screen_facts(&mut session, question_pipe.as_ref(), recorded_declaration);
                        if let Some((paste, pending)) =
                            tui_injection.next_prompt_paste(std::time::Instant::now(), screen)
                        {
                            if let Some((switchable, viewer_config, _)) = &mut viewer_setup {
                                let view_model = switchable.native_mut();
                                view_model.refocus_on_agent_input();
                                update_row_metadata_with_autofollow(view_model, viewer_config);
                                needs_redraw = true;
                            }
                            let written = session.write_input(&paste).is_ok();
                            tui_injection.prompt_paste_outcome(pending, written, tokio::time::Instant::now());
                        }
                        let screen = || tui_injection_screen_facts(&mut session, question_pipe.as_ref(), recorded_declaration);
                        tui_injection.maybe_offer(std::time::Instant::now(), screen);
                    }
                    // A delivered message for the agent: held for its prompt
                    // boundary and typed by the arm above.
                    Some(prompt) = tm_prompt_rx.recv() => {
                        match String::from_utf8(prompt.operation_id) {
                            Ok(operation_id) => {
                                let text = String::from_utf8_lossy(&prompt.prompt).into_owned();
                                tui_injection.enqueue_prompt(operation_id, text, std::time::Instant::now());
                            }
                            Err(error) => {
                                warn!(component = "ah-tui", operation = "tui_inject", %error, "ignoring a prompt operation whose id is not UTF-8");
                            }
                        }
                    }
                    // TUI injection: the injector claimed a notice. It is typed only if
                    // the gate is still open now — checked and written in this one
                    // step of the loop, so no operator keystroke lands in between —
                    // and on the same InjectInput path task-manager frames take.
                    Some(event) = tui_injection.next_event() => {
                        let screen = || tui_injection_screen_facts(&mut session, question_pipe.as_ref(), recorded_declaration);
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
                        own_input::press_submit_key(question_pipe.as_ref(), &mut session, &mut tui_injection);
                    }
                    // HD-AREQ6: an overload-resume wake is due, its probe
                    // answered, or its prompt's submit key is due.
                    step = overload_resume.next_step() => {
                        let bracketed_paste = session.term_features().bracketed_paste_2004;
                        for action in overload_resume.on_step(
                            step,
                            overload_resume_driver::now_ms(),
                            bracketed_paste,
                        ) {
                            match action {
                                overload_resume_driver::ResumeAction::Record(event) => {
                                    record_overload_resume_event(&session, &mut daemon_client, &event, &mut agent_event_idx);
                                }
                                overload_resume_driver::ResumeAction::Type(frame) => {
                                    own_input.type_resume_frame(
                                        question_pipe.as_ref(),
                                        &mut session,
                                        &mut tui_injection,
                                        &attended_at_ns,
                                        frame,
                                    );
                                }
                            }
                        }
                    }
                    // A delivered prompt's submit is confirmed by its composer,
                    // as `fleet-campaign send` confirms its Enter: the submit key
                    // again while the text stays, up to three presses.
                    _ = async {
                        match tui_verify_due {
                            Some(due) => tokio::time::sleep_until(due).await,
                            None => future::pending::<()>().await,
                        }
                    } => {
                        own_input::confirm_submit(question_pipe.as_ref(), &mut session, &mut tui_injection, recorded_declaration);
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
                            own_input.type_frame(
                                question_pipe.as_ref(),
                                &mut session,
                                &mut tui_injection,
                                &attended_at_ns,
                                origin,
                                own_input::OwnFrame::new(bytes),
                            );
                        }
                    }
                    // M14 human path: a human answer delivered for the currently PARKED
                    // native-TUI question. Routes through the question pipe's
                    // deliver_answer (recognize → drive → confirm), not a raw PTY write.
                    answer = recv_until_closed(&mut tm_answer_rx, &mut tm_answer_open, "task manager answer") => {
                        if let Some((deliverer, bytes)) = answer {
                            // HD-AREQ2: a human's answer is the least ambiguous
                            // human signal the recorder has. A person answered a
                            // question this session parked, so the session is
                            // attended — even though the answer reaches the PTY
                            // through the question pipe's recognize/drive/confirm
                            // rather than through `write_operator_input`. The
                            // Manager's answer is no sign of a person.
                            let answer = match deliverer {
                                ah_rest_api_contract::SessionDeliverer::Human => {
                                    observe_question_answer(&attended_at_ns, &bytes)
                                }
                                _ => String::from_utf8_lossy(&bytes).into_owned(),
                            };
                            debug!(answer = %answer, ?deliverer, "Received a question answer from task manager");
                            match question_pipe.as_mut().map(|pipe| pipe.deliver_answer_as(&answer, deliverer)) {
                                Some(true) => {
                                    debug!(?deliverer, "delivered the answer to the parked native-TUI question");
                                }
                                Some(false) => {
                                    warn!(?deliverer, "no parked native-TUI question takes the answer");
                                }
                                None => {
                                    warn!(?deliverer, "this recording has no native-TUI question pipe for the answer");
                                }
                            }
                        }
                    }
                    // An interrupt of the agent's turn: its interrupt keys, typed as a
                    // person's ("Esc to interrupt"). An agent with none is not sent a
                    // guess; the task manager does not send one for it.
                    interrupt = recv_until_closed(&mut tm_interrupt_rx, &mut tm_interrupt_open, "task manager interrupt") => {
                        if interrupt.is_some() {
                            match interrupt_keys {
                                Some(keys) => {
                                    debug!("interrupting the agent's turn with its interrupt keys");
                                    write_operator_input(
                                        &mut session,
                                        &mut tui_injection,
                                        &attended_at_ns,
                                        OperatorInputSource::Human,
                                        keys,
                                    );
                                }
                                None => {
                                    warn!("an interrupt of the turn arrived for an agent with no known interrupt keys; nothing was typed");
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
                                native_cancel_handover(
                        handover_context.as_ref(),
                        &mut native_pending,
                        &mut native_stop,
                        &mut quit_deadline,
                        &mut stand_down_cancelled,
        );
                                task_manager_stop_signal.get_or_insert(sig);
                                recorder_stop.get_or_insert(RecorderStop::Requested);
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
                                    native_cancel_handover(
                        handover_context.as_ref(),
                        &mut native_pending,
                        &mut native_stop,
                        &mut quit_deadline,
                        &mut stand_down_cancelled,
        );
                                    task_manager_stop_signal.get_or_insert(sig);
                                    recorder_stop.get_or_insert(RecorderStop::Requested);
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
                        // The recorder's own observations (a checkpoint heartbeat's, the
                        // state feed's) come back through this stream: not an input.
                        if matches!(&live_view_event, Some(SessionEvent::SessionActivityObservation(_))) {
                            quiet_wake = true;
                        }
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
                                let agent_report = matches!(event, SessionEvent::AgentSessionReport(_));
                                    // Also redraws the native footer's `N% ctx`.
                                    if switchable.feed_contract_session_event(event) {
                                    // LRC-AREQ2: the agent named its session (or a
                                    // new one, after a `/clear`): find the earlier
                                    // sessions its conversation continues in the
                                    // local daemon's store, for the lineage total.
                                    if agent_report {
                                        let query = switchable.activity().session_usage().lineage_query();
                                        if let (Some((native_ids, resumed)), Some(session_id)) =
                                            (query, args.session_id.as_deref())
                                        {
                                            if lineage_resolved_for.as_ref() != Some(&native_ids) {
                                                let lineage = crate::lineage::resolve_lineage_locally(
                                                    session_id,
                                                    &native_ids,
                                                    resumed,
                                                )
                                                .await;
                                                lineage_resolved_for = Some(native_ids);
                                                if let Some(lineage) = lineage {
                                                    info!(
                                                        target: LIVE_USAGE_LOG_TARGET,
                                                        sessions = lineage.sessions,
                                                        api_equivalent_usd = lineage.api_equivalent_usd,
                                                        partial = lineage.partial,
                                                        "live view resolved a lineage"
                                                    );
                                                    switchable.feed_session_event(
                                                        &ah_core::SessionEvent::CostLineage {
                                                            lineage,
                                                            ts: chrono::Utc::now(),
                                                        },
                                                    );
                                                }
                                            }
                                        }
                                    }
                                        needs_redraw = true;
                                        // LRC-AREQ1: what the live view's usage ledger
                                        // counted, the record the status row's figures
                                        // are built on (also what the remote-proxy e2e
                                        // observes the live view by).
                                        if let Some((request_id, role, source)) = usage {
                                            log_counted_usage(
                                                &request_id,
                                                &role,
                                                &source,
                                                switchable.usage_ledger(),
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
                            // NI-AREQ3: a login refusal the proxy passed on
                            // (the local proxy's notice, or a remote proxy's
                            // record) reaches the session's activity.
                            let signals: Vec<_> = login_rejections_of(&event)
                                .into_iter()
                                .map(|at_ms| ah_agent_activity::Signal::LoginRejected { at_ms })
                                .collect();
                            if !signals.is_empty() {
                                match state_feed.as_mut() {
                                    Some(feed) => {
                                        let emitted = feed.step(&mut activity, |_, _| signals);
                                        emit_state_feed_events(&session, &mut agent_event_idx, &mut daemon_client, emitted);
                                    }
                                    None => signals.into_iter().for_each(|signal| activity.apply(signal)),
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
                                remote_usage_delivered = true;
                                // LRC-AREQ1, "Record numbers": a hole in the
                                // remote proxy's numbers is written as a gap
                                // marker first.
                                for event in usage_feed.offer_remote(record) {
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
                        // LRC-AREQ2: the agent's own session id, from its session
                        // file's header (Codex's rollout `session_meta`), once
                        // per id, recorded and sent to the daemon and the live
                        // view for the lineage.
                        if let Some(report) = crate::lineage::agent_session_report_from_header(
                            &ev,
                            launch_resumes,
                            u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0),
                        ) {
                            if header_native_ids.insert(report.native_session_id.clone()) {
                                let event = SessionEvent::AgentSessionReport(report);
                                if let Err(error) = write_session_event_record(&session, &event, agent_event_idx, EVENT_TAG_SESSION_INFO) {
                                    warn!(%error, "Failed to record the agent's session id");
                                }
                                agent_event_idx = agent_event_idx.saturating_add(1);
                                if let Err(error) = send_sse_event(&mut daemon_client, event).await {
                                    warn!(%error, "Failed to send the agent's session id");
                                }
                            }
                        }
                            // LRC-AREQ1's fallback: the transcript's usage of each
                            // request, held for a proxy's record of it.
                            if transcript_usage_agent {
                                if let Some(record) =
                                    transcript_usage_record(&ev, usage_session_id.as_deref())
                                {
                                    if let Some(requests) = &local_requests {
                                        requests.seen();
                                    }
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
                                    if let Some(pipe) = question_pipe.as_mut() {
                                        pipe.observe_turn_started();
                                    }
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
                    _ = async {
                        match checkpoint_due {
                            Some(at) => tokio::time::sleep_until(at.into()).await,
                            None => future::pending::<()>().await,
                        }
                    } => {
                        quiet_wake = true;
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
                        // The input line the screen shows, kept for the resume of an
                        // upgrade (OD-4).
                        if activity.record().ui == ah_agent_activity::Ui::IdlePrompt {
                            if let Some(declaration) = recorded_declaration {
                                let screen = session.visible_texts();
                                activity.apply(ah_agent_activity::Signal::Draft(
                                    composer_reading(Some(declaration), Some(&screen)),
                                ));
                            }
                        }
                        if let Some(runner) = upgrade_runner.as_mut() {
                            let effects = runner.tick(&activity, now_ms);
                            apply_upgrade_effects(
                                effects,
                                &session,
                                &mut agent_event_idx,
                                &mut daemon_client,
                                session_socket_broadcast.as_ref(),
                                control_link.as_ref(),
                            )
                            .await;
                        }
                        if let Some(effects) = native_stop_step(
                            upgrade_runner.as_mut(),
                            handover_context.as_ref(),
                            recorded_declaration,
                            &mut session,
                            &mut native_pending,
                            &mut native_stop,
                            &mut quit_deadline,
                        ) {
                            apply_upgrade_effects(
                                effects,
                                &session,
                                &mut agent_event_idx,
                                &mut daemon_client,
                                session_socket_broadcast.as_ref(),
                                control_link.as_ref(),
                            )
                            .await;
                        }
                        if let Some(watch) = resume_watch.as_mut() {
                            if watch.confirmer.observe(now_ms, activity.record()) {
                                let watch = resume_watch.take().expect("checked above");
                                let confirmed = confirm_resume(&watch, now_ms, |bytes| {
                                    session.write_input(bytes).is_ok()
                                });
                                emit_state_feed_events(&session, &mut agent_event_idx, &mut daemon_client, confirmed);
                            }
                        }
                        checkpoint_schedule.looked(
                            activity.record(),
                            question_pipe.as_ref().is_some_and(|pipe| pipe.is_parked()),
                            std::time::Instant::now(),
                        );
                    }
                    // The agent has had its time to obey the quit of the hand-over:
                    // the supervisor retires its tree, SIGTERM first.
                    _ = async {
                        match quit_deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => future::pending::<()>().await,
                        }
                    } => {
                        quit_deadline = None;
                        warn!("the agent did not quit in time; retiring its tree");
                        arm_recorded_child_termination(
                            &mut session,
                            agent_pid,
                            15, // SIGTERM
                            &mut termination_deadline,
                        );
                    }
                    // The daemon asks to prepare an agent upgrade.
                    Some(request) = tm_prepare_rx.recv() => {
                        match upgrade_runner.as_mut() {
                            Some(runner) => {
                                let effects = runner.request(&request);
                                apply_upgrade_effects(
                                    effects,
                                    &session,
                                    &mut agent_event_idx,
                                    &mut daemon_client,
                                    session_socket_broadcast.as_ref(),
                                    control_link.as_ref(),
                                )
                                .await;
                                if let Some(effects) = native_stop_step(
                                    upgrade_runner.as_mut(),
                                    handover_context.as_ref(),
                                    recorded_declaration,
                                    &mut session,
                                    &mut native_pending,
                                    &mut native_stop,
                                    &mut quit_deadline,
                                ) {
                                    apply_upgrade_effects(
                                        effects,
                                        &session,
                                        &mut agent_event_idx,
                                        &mut daemon_client,
                                        session_socket_broadcast.as_ref(),
                                        control_link.as_ref(),
                                    )
                                    .await;
                                }
                            }
                            None => warn!("PrepareUpgrade for a recording with no session id; ignored"),
                        }
                    }
                    // The preparation's file work ended: fence, or abort.
                    effects = async {
                        match upgrade_runner.as_mut() {
                            Some(runner) => runner.completed().await,
                            None => future::pending().await,
                        }
                    } => {
                        apply_upgrade_effects(
                            effects,
                            &session,
                            &mut agent_event_idx,
                            &mut daemon_client,
                            session_socket_broadcast.as_ref(),
                            control_link.as_ref(),
                        )
                        .await;
                        if let Some(effects) = native_stop_step(
                            upgrade_runner.as_mut(),
                            handover_context.as_ref(),
                            recorded_declaration,
                            &mut session,
                            &mut native_pending,
                            &mut native_stop,
                            &mut quit_deadline,
                        ) {
                            apply_upgrade_effects(
                                effects,
                                &session,
                                &mut agent_event_idx,
                                &mut daemon_client,
                                session_socket_broadcast.as_ref(),
                                control_link.as_ref(),
                            )
                            .await;
                        }
                    }
                    _ = async {
                        match fusion_due {
                            Some(at) => tokio::time::sleep_until(at.into()).await,
                            None => future::pending::<()>().await,
                        }
                    }, if session_watcher_active => {
                        quiet_wake = true;
                        fusion_schedule.looked(std::time::Instant::now());
                        let attribution = native_attribution.take_events();
                        emit_state_feed_events(&session, &mut agent_event_idx, &mut daemon_client, attribution);
                        if let Some(feed) = state_feed.as_mut() {
                            let drained = session_file_event_rx.as_ref().is_none_or(|rx| rx.is_empty());
                            let emitted = feed.step(&mut activity, |feed, now_ms| {
                                let mut signals = feed.observe_followed(drained);
                                signals.extend(feed.tick(now_ms));
                                signals
                            });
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
                    // Agent Harbor's own held input (`own_input`) is released here too: two
                    // ticks in a row that find no dialog are its two looks.
                    _ = question_safety_tick.tick(), if question_pipe.as_ref().is_some_and(|pipe| pipe.needs_settle()) || own_input.is_holding() => {
                        if let Some(pipe) = question_pipe.as_mut() {
                            if pipe.needs_settle() {
                                let emitted = pipe.on_settled();
                                emit_question_pipe_events(&session, &mut agent_event_idx, &mut daemon_client, state_feed.as_mut(), &mut activity, emitted);
                            }
                        }
                        own_input.type_held_frame(
                            question_pipe.as_ref(),
                            &mut session,
                            &mut tui_injection,
                            &attended_at_ns,
                            own_input::ReleaseMoment {
                                now: std::time::Instant::now(),
                                last_output_at: last_pty_output_at,
                                resume_episode_open: overload_resume.episode_open(),
                                declaration: recorded_declaration,
                            },
                        );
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
                            Some(PtyEvent::Exit { code, signaled })
                                if native_stop.is_some()
                                    || (standing_down && !stand_down_cancelled)
                                    // A runner that has not confirmed its resume: its
                                    // agent's exit is a failed resume the old runner
                                    // rolls back, unless a request to end the session
                                    // came first.
                                    || (resume_watch.is_some()
                                        && !stand_down_cancelled
                                        && recorder_stop.is_none()
                                        && task_manager_stop_signal.is_none()) =>
                            {
                                // The agent was asked to quit for an upgrade: its end
                                // is the hand-over, not the session's. No follower, no
                                // daemon and no state feed is told the session ended,
                                // and no terminal status is emitted or left in the
                                // launch's settlement slot (NI-OD5).
                                info!(?code, signaled, "The agent ended as the hand-over of an upgrade");
                                session_containment.record_exit(code, signaled);
                                handed_over = true;
                                exited = true;
                                break;
                            }
                            Some(PtyEvent::Exit { code, signaled }) => {
                                info!(?code, signaled, "Process exited");
                                session_containment.record_exit(code, signaled);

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
                                    link.send_exit_status(exit_code).await;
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

                                // A supervised session's exit 0 is published as a wait for
                                // the manager (Agent Session Supervision SS-15): the wait's
                                // events precede the status.
                                let terminal_end = settle_terminal_status(code, signaled, recorder_stop, args.supervision.serves_supervised_launch(), terminal_status_sink.as_ref());
                                // Send exit status event if SSE streaming is enabled
                                if daemon_client.daemon.is_some() {
                                    for status_event in terminal_end.events(recorder_event_timestamp()) {
                                        if let Err(e) = send_sse_event(&mut daemon_client, status_event).await {
                                            warn!("Failed to send exit status event: {}", e);
                                        }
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
                                checkpoint_schedule.screen_changed(std::time::Instant::now());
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
                                        link.send_exit_status(exit_code).await;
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
                    _ = relay_busy_tick.tick(), if live_relay.as_ref().is_some_and(|relay| relay.terminal_busy()) => {
                        quiet_wake = true;
                        if let (Some(relay), Some((switchable, _, _))) = (live_relay.as_mut(), &mut viewer_setup) {
                            if let Some(notice) = relay.refresh_notice() {
                                switchable.native_mut().relay_notice = notice.clone();
                                switchable.activity_mut().set_relay_notice(notice);
                                needs_redraw = true;
                            }
                        }
                    }
                    _ = relay_tick.tick(), if live_relay.as_ref().is_some_and(|relay| relay.needs_notice_ticks()) => {
                        quiet_wake = true;
                        if let (Some(relay), Some((switchable, _, _))) = (live_relay.as_mut(), &mut viewer_setup) {
                            if let Some(notice) = relay.refresh_notice() {
                                switchable.native_mut().relay_notice = notice.clone();
                                switchable.activity_mut().set_relay_notice(notice);
                                needs_redraw = true;
                            }
                        }
                    }
                    _ = async {
                        match account_due {
                            Some(at) => tokio::time::sleep_until(at.into()).await,
                            None => future::pending::<()>().await,
                        }
                    }, if viewer_setup.is_some() => {
                        quiet_wake = true;
                        if let Some((switchable, _, _)) = &mut viewer_setup {
                            needs_redraw |= switchable.tick_account();
                        }
                    }
                    // A workspace tool the viewer hosts itself (no external
                    // multiplexer, `specs/TUI-PRD.md` § Task Window and
                    // Workspace Tools): its PTY is drained into its view, and
                    // the view closes once its process has ended and its last
                    // frame was drawn. The tick runs only while one is hosted.
                    _ = hosted_view_tick.tick(), if viewer_setup
                        .as_ref()
                        .is_some_and(|(switchable, _, _)| switchable.has_hosted_views()) => {
                        if let Some((switchable, _, _)) = &mut viewer_setup {
                            needs_redraw |= switchable.pump_and_reap_editors();
                        }
                    }
                    // An answer or a pushed change: the redraw below takes the flag.
                    _ = async {
                        match &account_answers {
                            Some(answers) => answers.arrived().await,
                            None => future::pending::<()>().await,
                        }
                    }, if viewer_setup.is_some() => {
                        quiet_wake = true;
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
                                    if let Some(pipe) = question_pipe.as_mut() {
                                        pipe.observe_turn_started();
                                    }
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
                        Some(ah_recorder::ipc::IpcCommand::AgentSessionReport { mut report, response_tx }) => {
                            report.resumed = launch_resumes;
                            // The agent's report of its own session (Claude
                            // Code's status line), recorded when it changed and
                            // sent to the daemon and the live view: the lineage
                            // and the cross-check of the cost popup.
                            if !ah_recorder::ipc::agent_session_report_changed(last_session_report.as_ref(), &report) {
                                let _ = response_tx.send(ah_recorder::ipc::Response::success(0, session.current_byte_offset(), ah_recorder::now_ns()));
                                continue;
                            }
                            let recorded = report.clone();
                            let event = SessionEvent::AgentSessionReport(report);
                            let written = write_session_event_record(&session, &event, agent_event_idx, EVENT_TAG_SESSION_INFO);
                            agent_event_idx = agent_event_idx.saturating_add(1);
                            let response = match written {
                                Ok(()) => match send_sse_event(&mut daemon_client, event).await {
                                    Ok(()) => {
                                        last_session_report = Some(recorded);
                                        ah_recorder::ipc::Response::success(0, session.current_byte_offset(), ah_recorder::now_ns())
                                    }
                                    Err(error) => ah_recorder::ipc::Response::error(error.to_string()),
                                },
                                Err(error) => ah_recorder::ipc::Response::error(error.to_string()),
                            };
                            let _ = response_tx.send(response);
                        }
                            Some(ah_recorder::ipc::IpcCommand::LaunchPrompt { token, text, response_tx }) => {
                                // The launch's own prompt (`ah agent start`,
                                // before the agent starts): typed at the
                                // boundary after the agent's first turn, by the
                                // delivered-prompt arm of this loop. Only from
                                // the launch this recorder handed its token to.
                                let taken = tui_injection.enqueue_launch_prompt(&launch_prompt_token, &token, text);
                                let response = match taken {
                                    Ok(()) => ah_recorder::ipc::Response::success(0, session.current_byte_offset(), ah_recorder::now_ns()),
                                    Err(reason) => {
                                        warn!(component = "ah-tui", operation = "launch_prompt", %reason, "refused a launch prompt");
                                        ah_recorder::ipc::Response::error(reason)
                                    }
                                };
                                let _ = response_tx.send(response);
                            }
                            Some(ah_recorder::ipc::IpcCommand::LaunchPromptAgentStarted { token, response_tx }) => {
                                // The launch that handed over the launch
                                // prompt starts the agent: the prompt's hold
                                // bound starts now, not at the hand-over.
                                let response = match tui_injection.launch_prompt_agent_started(&launch_prompt_token, &token, std::time::Instant::now()) {
                                    Ok(()) => ah_recorder::ipc::Response::success(0, session.current_byte_offset(), ah_recorder::now_ns()),
                                    Err(reason) => {
                                        warn!(component = "ah-tui", operation = "launch_prompt", %reason, "refused the agent's start report");
                                        ah_recorder::ipc::Response::error(reason)
                                    }
                                };
                                let _ = response_tx.send(response);
                            }
                            Some(ah_recorder::ipc::IpcCommand::SnapshotFailed { reason, response_tx }) => {
                                // A snapshot the session asked for was not taken:
                                // a warning in the session's log, once per reason.
                                let response = match snapshot_failures.warning(&reason, gate::now_ms()) {
                                    Some(event) => {
                                        let tag = ah_recorder::format::session_event_kind_tag(&event);
                                        let written = write_session_event_record(&session, &event, agent_event_idx, tag);
                                        agent_event_idx = agent_event_idx.saturating_add(1);
                                        match written {
                                            Ok(()) => match send_sse_event(&mut daemon_client, event).await {
                                                Ok(()) => ah_recorder::ipc::Response::success(0, session.current_byte_offset(), ah_recorder::now_ns()),
                                                Err(error) => ah_recorder::ipc::Response::error(error.to_string()),
                                            },
                                            Err(error) => ah_recorder::ipc::Response::error(error.to_string()),
                                        }
                                    }
                                    None => ah_recorder::ipc::Response::success(0, session.current_byte_offset(), ah_recorder::now_ns()),
                                };
                                let _ = response_tx.send(response);
                            }
                            Some(ah_recorder::ipc::IpcCommand::Gate { report, response_tx }) => {
                                // A report from the gate link (`gate`), sent
                                // on to the daemon like every session event.
                                let response = match ah_recorder::ipc::gate_event(&report, gate::now_ms()) {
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
                                    Err(reason) => {
                                        warn!(%reason, "gate report refused");
                                        ah_recorder::ipc::Response::error(reason)
                                    }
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
                    // The memory guard shed (memory_shed.rs; PMB-AREQ6 step 2):
                    // drop the held frame lines the recording holds, and skip
                    // the snapshots queued for commands that ended.
                    _ = shed_requested.notified() => {
                        let frame_lines = recording_terminal_state.borrow_mut().shed_frame_scrollback();
                        let mut skipped_snapshots = 0usize;
                        while cmdtrace_snapshot_rx.try_recv().is_ok() {
                            skipped_snapshots += 1;
                        }
                        warn!(
                            event = "recorder_memory_shed",
                            frame_lines,
                            skipped_snapshots,
                            "the recorder's memory guard shed: dropped held frame lines (the \
                             recording holds them) and skipped the queued command snapshots"
                        );
                    }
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
                        native_cancel_handover(
                        handover_context.as_ref(),
                        &mut native_pending,
                        &mut native_stop,
                        &mut quit_deadline,
                        &mut stand_down_cancelled,
        );
                        recorder_stop.get_or_insert(RecorderStop::Lost);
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

        // A context breakdown answer arrived (LRC-AREQ4), a hub's version
        // for the version popup (SVSB-AREQ12) or the hub's account data for
        // the runway segment and the account popup (SVSB-AREQ7): redraw what
        // shows it. All the flags are taken (`|`, not `||`), so none is left
        // set.
        needs_redraw |= viewer_setup.as_ref().is_some_and(|(s, _, _)| {
            s.context_breakdown_changed() | s.version_popup_changed() | s.account_changed()
        });

        if needs_redraw {
            frame_pacer.request();
        }
        if frame_pacer.take_if_due(std::time::Instant::now()) {
            if let Some((switchable, viewer_config, terminal)) = &mut viewer_setup {
                if let Some(relay) = live_relay.as_mut() {
                    draw_relayed_live_frame(switchable, viewer_config, terminal, relay, false);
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
            // The interval to the next frame runs from the end of this one
            // (see `crate::frame_pacer`).
            frame_pacer.drawn(std::time::Instant::now());
        }
    }

    // A frame still owed when the loop ended (paced, or deferred while the
    // terminal took an earlier one) holds the agent's last output: draw it,
    // so the screen the session leaves behind shows everything it printed.
    if let (Some((switchable, viewer_config, terminal)), Some(relay)) =
        (&mut viewer_setup, live_relay.as_mut())
    {
        if frame_pacer.due_at().is_some() || relay.redraw_deferred() {
            draw_relayed_live_frame(switchable, viewer_config, terminal, relay, true);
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
    // transcript records no proxy reported. A feed that waits on the
    // recorder's requests asks the hub now, and is given longer before its
    // first record (`REMOTE_USAGE_FIRST_DRAIN_IDLE`).
    if let Some(mut rx) = remote_usage_rx.take() {
        if let Some(requests) = &local_requests {
            requests.ending();
        }
        let deadline = tokio::time::Instant::now() + REMOTE_USAGE_DRAIN_MAX;
        while let Ok(Some(record)) = tokio::time::timeout(
            remote_usage_drain_idle(local_requests.is_some(), remote_usage_delivered)
                .min(deadline.saturating_duration_since(tokio::time::Instant::now())),
            rx.recv(),
        )
        .await
        {
            remote_usage_delivered = true;
            for event in usage_feed.offer_remote(record) {
                write_usage_record(&session, &mut daemon_client, &event, &mut agent_event_idx);
            }
        }
    }
    for event in usage_feed.flush() {
        write_usage_record(&session, &mut daemon_client, &event, &mut agent_event_idx);
    }
    // HD-AREQ6: the session ended, after the notices queued before the end
    // were recorded (an answer among them closes the episode for what it
    // is): an episode still open closes as `session_ended`. A hand-over is
    // not the session's end; the next runner records the rest.
    if !handed_over {
        if let Some(closed) = overload_resume.session_ended(overload_resume_driver::now_ms()) {
            record_overload_resume_event(
                &session,
                &mut daemon_client,
                &closed,
                &mut agent_event_idx,
            );
        }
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
        session_watcher_stop_notice.notify_waiters();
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
        // Rule 3's decisions taken in the watcher's last passes.
        let attribution = native_attribution.take_events();
        emit_state_feed_events(
            &session,
            &mut agent_event_idx,
            &mut daemon_client,
            attribution,
        );
        if let Err(error) = session.flush_fusion_all() {
            warn!(%error, "Failed to flush fusion buffer at session end");
        }
    }
    // OpenTelemetry (M7): the resource sampler's last window, before the
    // session ends.
    if let Some(sampler) = resource_sampler.take() {
        let _ = tokio::task::spawn_blocking(move || sampler.stop()).await;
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
        if handed_over {
            // The next runner binds this path: stop serving it, leave it.
            server.release_without_unlink().await;
        } else {
            server.shutdown().await;
        }
    }

    // Prompts still held were not delivered; say so before the link closes.
    tui_injection.abandon_prompts();
    send_prompt_acks(&mut tui_injection, control_link.as_ref());

    // The end record (§3.3) goes with the last frames.
    runner_supervision::stop_heartbeats(runner_heartbeats).await;
    let end_report = session_containment.finish_and_report();
    // Deliver the control link's last frames (the child's exit) and close it:
    // nothing reaches this session's PTY any more.
    if let Some(link) = control_link {
        if let Some(report) = end_report {
            link.send_report(report).await;
        }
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
        let viewer_workspace_root: Option<PathBuf> =
            crate::workspace_tools::recorded_session_workspace(args.repo.as_deref());
        let terminal_state = recording_terminal_state.clone();
        let viewer_config = activity_viewer_config.unwrap_or(ViewerConfig {
            terminal_cols: outer_cols,
            terminal_rows: outer_rows,
            scrollback: ah_recorder::LIVE_SCROLLBACK_LINES,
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
        // The finished recording's session events: the post-record viewer's
        // prevented-halts level and its Session Analytics view are folded
        // from them.
        let recorded_events = out_file.as_deref().map(recorded_session_events).unwrap_or_default();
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
            // The recorded session's workspace tools, opened from the status
            // row's chips in its workspace (`viewer_workspace_root`), as the
            // live recorder opens them: the session ended, but its workspace
            // stays the tools' working directory until branch cleanup
            // (`specs/TUI-PRD.md` § Task Window and Workspace Tools).
            workspace_tools_session_id: args.session_id.clone(),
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
            // Its agent's session reports name the conversation, whose
            // earlier sessions the local daemon's store holds (the lineage
            // total, LRC-AREQ2).
            live_session_event_rx: match out_file.as_deref() {
                Some(path) => Some(post_record_viewer_feed(path, &recorded_events).await),
                None => None,
            },
            shared_view_banner: None,
            has_native_view: true,
            recorded_replay: None,
            // The finished recording's events, for the Session Analytics view
            // its halts popup opens (`specs/Session-Viewer-Status-Bar.md`
            // § "Open analytics in the recorder and the viewers").
            recorded_session_events: recorded_events,
        };
        // Best-effort playback; don't fail the recording if the viewer errors.
        if let Err(err) = run_session_viewer(deps).await {
            warn!("Agent Activity UI failed: {}", err);
        }
    }

    info!(ahr_file = ?out_file, "Recording complete");

    // The agent ended on its own while the stop was under way, or a stop
    // request ended the session: what was written for the hand-over goes.
    if !handed_over {
        native_cancel_handover(
            handover_context.as_ref(),
            &mut native_pending,
            &mut native_stop,
            &mut quit_deadline,
            &mut stand_down_cancelled,
        );
        if let Some(context) = handover_context.as_ref() {
            context.discard_transition();
        }
    }

    // Drain any pending SessionEvents to the daemon before returning. A
    // hand-over keeps the connection until the new runner has said `resumed`
    // (as the headless runner does): the daemon marks a session whose
    // recorder connections have all closed stopped after a short grace, which
    // the new runner's start could outlast.
    let mut last_emitted = None;
    let mut held_daemon_client = None;
    if let Some(client) = daemon_client.daemon.take() {
        let emitted = client.emitted_counter();
        if handed_over {
            client.drain().await;
            last_emitted = Some(emitted.load(std::sync::atomic::Ordering::SeqCst));
            held_daemon_client = Some(client);
        } else {
            let _ = client.close().await;
            last_emitted = Some(emitted.load(std::sync::atomic::Ordering::SeqCst));
        }
    }

    // The agent's end was the hand-over: start the new runner and wait for it
    // to confirm the resume (steps 4 to 6 of Stop and resume).
    if handed_over {
        let leftovers = runner_files.as_mut().map(|files| files.hand_over()).unwrap_or_default();
        let Some(context) = handover_context.as_ref() else {
            anyhow::bail!("the agent ended as a hand-over, but none was planned");
        };
        let Some(plan) = native_stop.as_ref() else {
            // No stop of this runner's own: it adopted a session and its resume
            // was not confirmed (the agent ended, or the old runner asked it to
            // stand down). It tells no one the session ended; the old runner
            // takes the session back.
            if resume_watch.is_none() {
                anyhow::bail!("the agent ended as a hand-over, but none was planned");
            }
            if let Some(client) = held_daemon_client {
                let _ = client.close().await;
            }
            // The session goes back to the old runner: nothing to settle.
            if let Some(terminal) = terminal_status_sink.as_ref() {
                terminal.mark_handed_over();
            }
            context
                .finish_stand_down(last_emitted)
                .context("writing the final manifest of a runner that stands down")?;
            warn!(
                generation = context.generation,
                "stood down: the resume was not confirmed, so the previous runner takes the session back"
            );
            return Ok(());
        };
        let outcome = run_successor(context, plan, last_emitted, &leftovers).await;
        return conclude_native_handover(
            context,
            plan,
            &leftovers,
            held_daemon_client,
            outcome,
            terminal_status_sink.as_ref(),
        )
        .await;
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
        task_manager_stop_signal,
        process_exit_code,
    )
}
