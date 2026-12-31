// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`execute_with_passthrough_api`]: the recorder backend that serves its
//! agent through the passthrough API (Windows `recording_backend`).
//!
//! Moved out of `record.rs` unchanged to keep it within the
//! repository's file-size limit.

use super::*;

pub async fn execute_with_passthrough_api(mut args: RecordArgs) -> Result<()> {
    // This backend runs only on Windows (`recording_backend` in ah-cli),
    // where a launch has no stop-signal handling to hand over; release it
    // anyway, so a launch's handling never outlives the start of its
    // recorder on any backend.
    args.stop_signal_handover.release().await;
    let terminal_status_sink = args.terminal_status.clone();
    crate::runner_adopt::apply(&mut args)?;
    // Where the manifest and the agent file go, before anything is written
    // or spawned; removed again when this runner exits.
    let mut runner_files = settle_runner_files(&mut args);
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
    // The session cgroup of the agent this runner starts (Agent Session
    // Supervision §5, M4); dropped before `runner_files` (see `execute`).
    let supervision = args.supervision.settings();
    let mut session_containment = session_containment::RunnerContainment::establish(
        args.session_id.as_deref(),
        args.runner_manifest.as_deref(),
        args.supervision.execution_epoch,
        supervision.heartbeat_interval,
    );
    // The upgrade driver (Live-Upgrades "Stop and resume").
    let handover_context =
        crate::runner_handover::HandoverContext::from_args(&args, (pty_cols, pty_rows));
    let stop_refusal = stop_refusal_for(
        handover_context.as_ref(),
        &crate::runner_handover::HostFacts {
            embedded_viewer: false,
            private_session_socket: _own_session_socket.is_some(),
        },
    );
    let upgrade_runner = upgrade_runner_for(&args, stop_refusal);
    let handover_signal =
        upgrade_runner.as_ref().map(|_| ah_recorder::handover::HandoverSignal::new());
    // A runner that adopted a session has not confirmed its resume: until it
    // does, its agent's exit is a failed resume the old runner rolls back, not
    // the session's end (`specs/Live-Upgrades.md` § Failure and rollback).
    if args.adoption.adopted.is_some() {
        if let Some(signal) = &handover_signal {
            signal.arm_until_confirmed();
        }
    }
    let handover_slot: std::sync::Arc<std::sync::Mutex<Option<StopState>>> = Default::default();
    let (upgrade_requests_tx, upgrade_requests_rx) =
        mpsc::unbounded_channel::<ah_core::task_manager_wire::PrepareUpgradePayload>();
    let (upgrade_frames_tx, upgrade_frames_rx) = mpsc::unbounded_channel::<TaskManagerMessage>();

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
    // recording. It is what `ah agent notifications`, `ah agent list-background`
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
    // The agent's commands, from the command-trace bridge (it exists when the
    // live Anti-Halting Monitor brings one). Subscribed before the agent
    // starts, so its first commands are not missed.
    let (passthrough_trace_events, _) = broadcast::channel::<AgentCommandEvent>(256);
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
    env_vars.extend(notification_reads_declaration(
        passthrough_notification_socket.as_deref(),
        passthrough_capture_sink.as_ref().map(|sink| sink.path.as_path()),
        passthrough_nested,
    ));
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
                direct_events_requested(&args),
                args.adoption
                    .adopted
                    .as_ref()
                    .and_then(|adopted| adopted.last_emitted_frame_seq),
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
            args.resume_native_session.as_deref(),
        )?
        .map(|plan| listing_recorded_native_sessions(plan, &args))
        .map(|plan| plan.continuing_launch(ah_agents::launch_resume(agent_type, &args.args)))
        .map(|plan| plan.forking_launch(launch_fork_of(&args, agent_type))),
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
    // Whether the agent was launched to resume an earlier conversation: the
    // agent's session reports say so (the lineage total, LRC-AREQ2).
    let launch_resumes = crate::lineage::launch_resumes_a_session(&args.command, &args.args);
    // The session the launch's own arguments name as the one it continues,
    // reported by the hook task when it starts (LRC-AREQ2).
    let hook_launch_report = crate::lineage::agent_session_report_from_launch(
        &args.command,
        &args.args,
        u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0),
    );
    // That id is reported once: the watcher, which follows the same session
    // (`ah_agents::launch_resume`), does not report its header again.
    let launch_reported_native_id =
        hook_launch_report.as_ref().map(|report| report.native_session_id.clone());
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
    // A protected macOS system binary (`/bin/sh -c …`, as distribution
    // wrappers start agents) starts as its drop-in replacement, which takes
    // the shim, as the shim's own hooks would start it below the agent.
    let sip_replacement = env_script
        .is_none()
        .then(|| ah_agents::sip_replacement_launch(&args.command, child_path.as_deref()))
        .flatten();
    let passthrough_image_blocker = match (&env_script, &env_script_spawn) {
        (Some(_), Some(_)) => None,
        (Some(_), None) => Some(
            "the recorded command is a `#!/usr/bin/env` script whose interpreter this recorder \
             cannot start exactly as `env` would (a file of that name in the working directory \
             would be found first), and `/usr/bin/env` cannot take the shim",
        ),
        (None, _) => ah_agents::recorded_image_blocker_in(
            sip_replacement.as_deref().unwrap_or(&args.command),
            child_path.as_deref(),
        ),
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
    // The gate link, for a launcher child only (`gate::link_env`); none for
    // a remote command-exec recording, whose command cannot reach it.
    #[cfg(unix)]
    let gate_link_child = Arc::new(std::sync::atomic::AtomicU32::new(0));
    #[cfg(unix)]
    if remote_command_socket.is_none() {
        let depth = ah_recorder::gate_link::LauncherDepth::PtyChild;
        env_vars.extend(gate::link_env(&hook_server, &args, depth, &gate_link_child));
    }

    // The `#!/usr/bin/env NAME` agent the shim was injected for starts as
    // `env` would start it (see `env_script_spawn` above).
    // So does the protected system binary the shim was injected for (see
    // `sip_replacement` above).
    // Read before the recorder takes the command.
    let question_agent =
        question_agent_from_software(args.agent_software.as_deref(), &args.command, &args.args);
    let native_tui_auto_answer = args.native_tui_auto_answer;
    let (passthrough_command, passthrough_args) =
        match env_script_spawn.filter(|_| anti_halting_bridge.is_some()) {
            Some(launch) => (launch.argv0, launch.args),
            None => match sip_replacement.filter(|_| anti_halting_bridge.is_some()) {
                Some(replacement) => (replacement, args.args),
                None => (args.command, args.args),
            },
        };

    // The recording's control connection to the task manager, which carries
    // its terminal to the task manager's followers (the WebUI terminal panel,
    // `/pty`) and their input back (`passthrough_control_bridge`). The stop
    // is said when the session is handed over (see where the bridge ends).
    let (control_bridge_stop, control_bridge_stop_rx) = tokio::sync::watch::channel(false);
    let mut report_chan = runner_supervision::BridgeReportChannel::new();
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
                upgrade: upgrade_runner.as_ref().map(|_| {
                    crate::passthrough_control_bridge::BridgeUpgrade {
                        requests: upgrade_requests_tx.clone(),
                        frames: upgrade_frames_rx,
                    }
                }),
                stop: control_bridge_stop_rx,
                reports: report_chan.bridge_end(
                    &supervision,
                    args.runner_manifest.as_deref(),
                    session_id,
                    args.supervision.daemon_sockets(),
                ),
                questions: None,
            })
        }
        _ => None,
    };
    let (report_tx, report_beats) = report_chan.runner_end(session_containment.reporter());

    // A local agent joins the session cgroup, whose baseline is taken and
    // recorded first; a command run on a remote host has none here.
    let local_agent = remote_command_socket.is_none();
    let session_cgroup_join = if local_agent {
        session_containment.prepare()
    } else {
        None
    };

    // HD-AREQ6: episodes the recorder before this one left open.
    let abandoned_resumes = overload_resume_adoption::left_open(
        args.out_file.as_deref(),
        args.adoption.adopted.is_some(),
    );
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
        input_gate: upgrade_runner.as_ref().map(UpgradeRunner::gate),
        handover: handover_signal.clone(),
        session_cgroup_join,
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
    #[cfg(unix)]
    if let Some(pid) = recorder.child_pid() {
        gate_link_child.store(pid, std::sync::atomic::Ordering::SeqCst);
    }
    if local_agent {
        session_containment.adopt(recorder.child_pid());
    }
    // OpenTelemetry (M7): while the session exports, the recorder samples
    // its agent's process tree, on a thread of its own, for the session's
    // `ah.session.cpu.utilization` and `ah.session.io.bytes`. A recording
    // that exports nothing starts no sampler, and a remote command-exec
    // recording (no local agent) samples nothing. Declared after
    // `_finish_telemetry`, so on an early return it is dropped — its last
    // window emitted — before the session span ends.
    let passthrough_resource_sampler = passthrough_telemetry
        .as_ref()
        .zip(recorder.child_pid())
        .and_then(|(telemetry, pid)| {
            ah_recorder::resource_sampler::ResourceSampler::for_session(telemetry, pid)
        });

    // OpenTelemetry (M3): the agent's commands, from the command trace,
    // become `ah.command_exec` spans (the foreground recorder's
    // `trace_agent_command`). Without a command-trace bridge the broadcast
    // closes at once and so does this task.
    let passthrough_command_spans = match (passthrough_telemetry.clone(), passthrough_trace_rx) {
        (Some(telemetry), Some(mut trace_rx)) if anti_halting_bridge.is_some() => {
            Some(tokio::spawn(async move {
                loop {
                    match trace_rx.recv().await {
                        Ok(event) => trace_agent_command(&telemetry, &event),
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
    // Notified whenever `session_watcher_stop` is set, so native-session
    // discovery learns it without polling the flag (AHR-Event-Fusion.md
    // § "Tail wakeups").
    let session_watcher_stop_notice = std::sync::Arc::new(tokio::sync::Notify::new());
    let feed_tx = PassthroughFeed::new(
        recorder.session_event_feed_sender_with_source_stop(
            session_watcher_stop.clone(),
            Some(session_watcher_stop_notice.clone()),
        ),
        passthrough_telemetry.clone(),
    )
    .with_overload_resume(args.overload_resume.clone().unwrap_or_default());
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
    // The transcript fallback reads Claude Code's `message.usage`.
    let transcript_usage = matches!(
        recorder_watcher_agent_type,
        Some(ah_core::AgentType::ClaudeCode)
    );
    // Each usage record the recorder sees itself tells the hub's feed of a
    // request; only an agent whose transcript is read has such records in a
    // remote launch, so only it waits on them.
    let local_requests = transcript_usage.then(crate::live_usage_feed::LocalRequests::new);
    let usage_feed_task = tokio::spawn(run_passthrough_usage_feed(
        usage_input_rx,
        spawn_remote_usage_feed(
            args.remote_usage.as_ref(),
            args.session_id.as_deref(),
            local_requests.clone(),
        ),
        feed_tx.clone(),
        event_forwarder.as_ref().map(|forwarder| forwarder.sender()),
        session_watcher_stop.clone(),
        local_requests,
    ));
    let transcript_usage_tx = transcript_usage.then(|| usage_input_tx.clone());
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
    let mut hook_attribution = NativeAttributionRecorder::new(
        watcher_plan.as_ref(),
        session_watcher_active && recorder_watcher_agent_type.is_some(),
    );
    // NI-M3: Claude Code's state, from its hooks and its transcript ledger.
    let state_feed = SessionStateFeed::for_launch(
        args.agent_software.as_deref(),
        watcher_plan
            .as_ref()
            .map(ah_agents::NativeSessionWatchPlan::main_transcript_followed),
        args.adoption
            .adopted
            .as_ref()
            .and_then(|adopted| adopted.ledger_rebuild.as_ref()),
    )
    .map(|feed| std::sync::Arc::new(std::sync::Mutex::new(feed)));
    // The passthrough recorder runs no command-tree supervisor, so no process
    // tree feeds the record here (LU-M5).
    let (hook_observability, _) = crate::activity_tree::activity_observability(
        args.agent_software.as_deref(),
        &crate::activity_tree::TreeFeed::None,
        state_feed.is_some(),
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
        // The last agent session report recorded, likewise.
        let mut last_session_report: Option<ah_rest_api_contract::SessionAgentSessionReportEvent> =
            None;
        let mut snapshot_failures = ah_recorder::ipc::SnapshotFailures::default();
        let activity = hook_activity;
        forward_overload_resume_closes(&hook_feed, hook_events.as_ref(), abandoned_resumes).await;
        // LRC-AREQ2: a launch whose own arguments name the session it
        // continues (`codex resume <uuid>`, `opencode --session <id>`)
        // reports that id now, marked as coming from the launch arguments,
        // before the agent writes to the session (the watcher follows it
        // from then on).
        if let Some(report) = hook_launch_report {
            if let Err(error) = forward_passthrough_session_event(
                &hook_feed,
                hook_events.as_ref(),
                SessionEvent::AgentSessionReport(report),
                EVENT_TAG_SESSION_INFO,
            )
            .await
            {
                warn!(%error, "Failed to record the session the launch continues");
            }
        }
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    if hook_stop.load(std::sync::atomic::Ordering::SeqCst) {
                        let events = hook_attribution.take_events();
                        forward_state_feed_events(&hook_feed, hook_events.as_ref(), events).await;
                        break;
                    }
                    // NI-AREQ3: the login refusals the proxy passed on since
                    // the last tick, before the clock moves the state on.
                    let rejections = hook_feed.take_login_rejections();
                    let mut events = apply_to_state_feed(hook_state_feed.as_deref(), &activity, |feed, now_ms| {
                        rejections.into_iter().chain(feed.tick(now_ms)).collect()
                    });
                    events.extend(hook_attribution.take_events());
                    forward_state_feed_events(&hook_feed, hook_events.as_ref(), events).await;
                    // HD-AREQ6: an episode past its schedule's span.
                    let overdue = hook_feed.overload_resume.abandon_overdue();
                    forward_overload_resume_closes(&hook_feed, hook_events.as_ref(), overdue).await;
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
                        apply_activity_and_forward(&activity, signal.clone(), awaiting_input, &hook_feed, hook_events.as_ref()).await;
                        let events = apply_to_state_feed(hook_state_feed.as_deref(), &activity, |feed, _| {
                            feed.turn_boundary(&signal);
                            Vec::new()
                        });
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
                    Some(ah_recorder::ipc::IpcCommand::SubAgent { response_tx, .. }) => {
                        // A sub-agent of the launch started or stopped. The
                        // transcript ledger keeps the sub-agents, by agent id
                        // (T1); the hooks' copy, by call id, would count each
                        // one twice, and without the ledger it does not stand
                        // in for it: the class is then unobservable, and a
                        // signal would make it known (operator decision,
                        // 2026-11-12; Session-Activity-States.md § Where the
                        // state is computed and how it travels).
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
                    Some(ah_recorder::ipc::IpcCommand::LaunchPrompt { response_tx, .. }) => {
                        // Nothing here can type at the agent's prompt
                        // boundary: refused, so the launch keeps the prompt
                        // in the agent's first turn.
                        let _ = response_tx.send(ah_recorder::ipc::Response::error(
                            "the passthrough recorder types no launch prompt".into(),
                        ));
                    }
                    Some(ah_recorder::ipc::IpcCommand::LaunchPromptAgentStarted { response_tx, .. }) => {
                        // It held no launch prompt (above), so there is no
                        // hold to start.
                        let _ = response_tx.send(ah_recorder::ipc::Response::error(
                            "the passthrough recorder holds no launch prompt".into(),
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
                    Some(ah_recorder::ipc::IpcCommand::AgentSessionReport { mut report, response_tx }) => {
                        // The agent's report of its own session (Claude
                        // Code's status line): recorded when it changed.
                        report.resumed = launch_resumes;
                        if !ah_recorder::ipc::agent_session_report_changed(last_session_report.as_ref(), &report) {
                            let _ = response_tx.send(ah_recorder::ipc::Response::success(0, 0, ah_recorder::now_ns()));
                            continue;
                        }
                        let recorded = report.clone();
                        let event = SessionEvent::AgentSessionReport(report);
                        let response = match forward_passthrough_session_event(&hook_feed, hook_events.as_ref(), event, EVENT_TAG_SESSION_INFO).await {
                            Ok(()) => {
                                last_session_report = Some(recorded);
                                ah_recorder::ipc::Response::success(0, 0, ah_recorder::now_ns())
                            }
                            Err(error) => ah_recorder::ipc::Response::error(error.to_string()),
                        };
                        let _ = response_tx.send(response);
                    }
                    Some(ah_recorder::ipc::IpcCommand::SnapshotFailed { reason, response_tx }) => {
                        // A snapshot the session asked for was not taken: a
                        // warning in the session's log, once per reason.
                        let response = match snapshot_failures.warning(&reason, gate::now_ms()) {
                            Some(event) => {
                                let tag = ah_recorder::format::session_event_kind_tag(&event);
                                match forward_passthrough_session_event(&hook_feed, hook_events.as_ref(), event, tag).await {
                                    Ok(()) => ah_recorder::ipc::Response::success(0, 0, ah_recorder::now_ns()),
                                    Err(error) => ah_recorder::ipc::Response::error(error.to_string()),
                                }
                            }
                            None => ah_recorder::ipc::Response::success(0, 0, ah_recorder::now_ns()),
                        };
                        let _ = response_tx.send(response);
                    }
                    Some(ah_recorder::ipc::IpcCommand::Gate { report, response_tx }) => {
                        // A report from the gate link (`gate`).
                        let event = ah_recorder::ipc::gate_event(&report, gate::now_ms());
                        let response = match event {
                            Ok(event) => match forward_passthrough_session_event(&hook_feed, hook_events.as_ref(), event, EVENT_TAG_SESSION_INFO).await {
                                Ok(()) => ah_recorder::ipc::Response::success(0, 0, ah_recorder::now_ns()),
                                Err(error) => ah_recorder::ipc::Response::error(error.to_string()),
                            },
                            Err(reason) => {
                                warn!(%reason, "gate report refused");
                                ah_recorder::ipc::Response::error(reason)
                            }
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
            let watcher_attribution = NativeAttributionRecorder::new(Some(&watcher_plan), false);
            if let Some(mut session_file_event_rx) = ah_agents::spawn_recorder_session_watcher(
                agent_type,
                watcher_plan
                    .with_agent_pid(recorder.child_pid())
                    // The daemon this recording records to watches its
                    // native session roots for it (AHR-Event-Fusion.md
                    // § "Discovery wakeups through the daemon").
                    .with_native_watch_sockets(
                        args.supervision.native_watch_sockets(args.task_manager_socket.as_deref()),
                    )
                    .with_stop_notice(Some(session_watcher_stop_notice.clone())),
                session_watcher_stop.clone(),
            ) {
                let feed_tx = feed_tx.clone();
                let structured_event_tx = event_forwarder.as_ref().map(|sink| sink.sender());
                let anti_halting_input = anti_halting_input.clone();
                let codex_activity = activity.clone();
                let transcript_usage_tx = transcript_usage_tx.clone();
                let transcript_session_id = args.session_id.clone();
                let watcher_state_feed = state_feed.clone();
                let mut watcher_attribution = watcher_attribution;
                let launch_reported_native_id = launch_reported_native_id.clone();
                watcher_forward_handle = Some(tokio::spawn(async move {
                    // The native session ids the agent's session-file headers
                    // named, reported once each (LRC-AREQ2), and the one the
                    // hook task reported from the launch's arguments.
                    let mut header_native_ids: std::collections::BTreeSet<Vec<u8>> =
                        launch_reported_native_id.into_iter().collect();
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
                                // T0: the ledger's classes, once the watcher
                                // follows the transcript and every line it
                                // sent has been applied here.
                                let drained = session_file_event_rx.is_empty();
                                let state_events = apply_to_state_feed(
                                    watcher_state_feed.as_deref(),
                                    &codex_activity,
                                    |feed, _| feed.observe_followed(drained),
                                );
                                forward_state_feed_events(
                                    &feed_tx,
                                    structured_event_tx.as_ref(),
                                    state_events,
                                )
                                .await;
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
                        // LRC-AREQ2: the agent's own session id, from its
                        // session file's header (Codex's rollout
                        // `session_meta`), once per id, for the lineage.
                        if let Some(report) = crate::lineage::agent_session_report_from_header(
                            &ev,
                            launch_resumes,
                            u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0),
                        ) {
                            if header_native_ids.insert(report.native_session_id.clone()) {
                                if let Err(error) = forward_passthrough_session_event(
                                    &feed_tx,
                                    structured_event_tx.as_ref(),
                                    SessionEvent::AgentSessionReport(report),
                                    EVENT_TAG_SESSION_INFO,
                                )
                                .await
                                {
                                    warn!(%error, "Failed to record the agent's session id");
                                }
                            }
                        }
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
                    // T0, once more after the watcher's channel closed: a
                    // watcher that failed closed clears its follow flag only
                    // a moment before it closes the channel, which a tick
                    // rarely lands in. Every event it sent has been applied.
                    let state_events = apply_to_state_feed(
                        watcher_state_feed.as_deref(),
                        &codex_activity,
                        |feed, _| feed.observe_followed(true),
                    );
                    forward_state_feed_events(&feed_tx, structured_event_tx.as_ref(), state_events)
                        .await;
                    // Rule 3's decisions taken in the watcher's last passes,
                    // after the agent exited and the hook task stopped
                    // draining them; they go with the transcript's last events.
                    forward_state_feed_events(
                        &feed_tx,
                        structured_event_tx.as_ref(),
                        watcher_attribution.take_events(),
                    )
                    .await;
                }));
            }
        }
    }

    // M10: record the live monitor's session events (resume confirmations,
    // hand-overs) in the recording and on the REST socket, until the stop
    // signal (`hand_over::spawn_anti_halting_forwarder`).
    let anti_halting_forwarder = anti_halting_bridge.as_ref().map(|_| {
        hand_over::spawn_anti_halting_forwarder(
            anti_halting_events_rx,
            feed_tx.clone(),
            event_forwarder.as_ref().map(|forwarder| forwarder.sender()),
            session_watcher_stop.clone(),
            anti_halting_input.clone(),
        )
    });

    // Passthrough mode has its own event loop and therefore must install the
    // same wrapper-signal lifecycle bridge as the foreground recorder path.
    // The sendable shutdown handle wakes the recorder so it can terminate and
    // reap its validated PTY child process group before this wrapper exits.
    let passthrough_stopped_because = Arc::new(std::sync::OnceLock::new());
    #[cfg(unix)]
    let lifecycle_shutdown_task = spawn_passthrough_lifecycle_shutdown(
        recorder.shutdown_handle(),
        parent_lifetime_bound,
        Arc::clone(&passthrough_stopped_because),
    )?;

    // The upgrade driver's task (Live-Upgrades "Stop and resume", steps 1 and
    // 2). It ends with the session, on the same signal as the other producers
    // holding a feed sender.
    if let Some(runner) = upgrade_runner {
        let declaration = args
            .agent_software
            .as_deref()
            .and_then(ah_agent_activity::declaration_for_software);
        let handover =
            handover_context.clone().zip(handover_signal.clone()).map(|(context, signal)| {
                HandoverParts {
                    context,
                    signal,
                    input: recorder.input_sender(),
                    gate: runner.gate(),
                    shutdown: recorder.shutdown_handle(),
                    slot: handover_slot.clone(),
                }
            });
        // A runner that adopted a session can be asked to stand down until it
        // has confirmed the resume of its agent.
        #[cfg(unix)]
        if args.adoption.adopted.is_some() {
            if let Some(parts) = &handover {
                spawn_stand_down_listener(parts.signal.clone(), parts.shutdown.clone())?;
            }
        }
        // A runner that adopted a session confirms the resume of its agent.
        let resume = args.adoption.adopted.as_ref().zip(handover_context.as_ref()).and_then(
            |(_, context)| {
                let manifest = args.runner_manifest.clone()?;
                let state_dir = context.predecessor_state_dir();
                let starts_turn_itself = declaration.is_some_and(|declaration| {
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
            },
        );
        tokio::spawn(run_passthrough_upgrade_driver(PassthroughUpgradeDriver {
            runner,
            requests: upgrade_requests_rx,
            daemon_frames: upgrade_frames_tx,
            activity: activity.clone(),
            followers: recorder.follower_feed(),
            feed: feed_tx.clone(),
            events: event_forwarder.as_ref().map(|sink| sink.sender()),
            stop: session_watcher_stop.clone(),
            declaration,
            handover,
            resume_input: resume.as_ref().map(|_| recorder.input_sender()),
            resume,
        }));
    }
    // Where the bridge's question pipe reports (`passthrough_questions`).
    let mut question_events = (question_agent.is_some() && control_bridge.is_some())
        .then(|| event_forwarder.as_ref().map(|forwarder| forwarder.sender()))
        .flatten()
        .map(|sink| {
            spawn_question_events(
                sink,
                &feed_tx,
                &activity,
                &state_feed,
                &session_watcher_stop,
            )
        });
    // Only the producers retain feed senders during finalization; the usage
    // feed's inputs close with theirs.
    drop(feed_tx);
    drop(usage_input_tx);
    drop(transcript_usage_tx);
    // The bridge runs the question pipe this recorder has none of.
    let control_bridge = control_bridge.map(|mut config| {
        config.questions = question_agent.zip(question_events.take()).map(|(agent, events)| {
            bridge_questions(
                agent,
                events,
                recorder.input_sender(),
                native_tui_auto_answer,
                &config,
            )
        });
        config
    });
    drop(question_events);
    let control_bridge_task =
        control_bridge.map(|config| tokio::spawn(crate::passthrough_control_bridge::run(config)));
    // Run until completion.
    let recorder_result = recorder.run().await;
    // The agent has exited (or was handed over): the sampler takes its last
    // sample and emits its last window, off the runtime's threads.
    if let Some(sampler) = passthrough_resource_sampler {
        let _ = tokio::task::spawn_blocking(move || sampler.stop()).await;
    }
    let handed_over = matches!(&recorder_result, Ok(result) if result.handed_over);
    // The end record (§3.3).
    if let Ok(result) = &recorder_result {
        session_containment.record_exit(result.exit_status.code, result.exit_status.signaled);
    }
    runner_supervision::end_passthrough(&mut session_containment, report_beats, report_tx).await;
    if !handed_over {
        // The session ends without handing over (a stop request after the
        // fence, or the agent ended on its own while the stop was under way):
        // the hand-off that was written for a hand-over (it holds the launch
        // environment) and the upgrade state are of no use, and the quit timer
        // is moot.
        let stopping =
            handover_slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(stopping) = stopping {
            stopping.timer.abort();
        }
        if let Some(context) = handover_context.as_ref() {
            context.discard_transition();
        }
    }
    if let Some(mut task) = control_bridge_task {
        if handed_over {
            // The session socket is the next runner's now: a bridge that
            // reconnected to it would forward the next runner's terminal over
            // this runner's link. Stop it rather than abort it, so it still
            // ends the way a recording's end does: its forwarders stop, and
            // its link delivers what is queued (the driver's last upgrade
            // frames) and closes, giving up this session's recorder role.
            // Only a bridge that overruns that is aborted.
            let _ = control_bridge_stop.send(true);
            if tokio::time::timeout(Duration::from_secs(10), &mut task).await.is_err() {
                task.abort();
                let _ = task.await;
            }
        } else {
            // The bridge ends with the session socket; give its link the time
            // to deliver what is queued, but never hold the recording's exit
            // for it.
            let _ = tokio::time::timeout(Duration::from_secs(10), task).await;
        }
    }
    session_watcher_stop.store(true, std::sync::atomic::Ordering::SeqCst);
    session_watcher_stop_notice.notify_waiters();
    hook_server.shutdown().await;
    let _ = hook_task.await;
    #[cfg(unix)]
    {
        lifecycle_shutdown_task.abort();
        let _ = lifecycle_shutdown_task.await;
    }
    let result = recorder_result?;
    session_containment.record_exit(result.exit_status.code, result.exit_status.signaled);

    // FM1 (passthrough): stop the watcher and let the forwarding task wind down
    // (its send loop breaks once the recorder's feed receiver is dropped).
    if session_watcher_active {
        session_watcher_stop.store(true, std::sync::atomic::Ordering::SeqCst);
        session_watcher_stop_notice.notify_waiters();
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
    if handed_over {
        // The agent's end is the hand-over, not the session's: no exit state
        // and no terminal status (`specs/Live-Upgrades.md` § Stop and resume,
        // step 3). The recording is closed and the socket released.
        return complete_handover(
            handover_context,
            handover_slot,
            handover_signal.clone(),
            event_forwarder,
            runner_files.as_mut(),
            terminal_status_sink.as_ref(),
        )
        .await;
    }
    let exit_state = apply_to_state_feed(state_feed.as_deref(), &activity, |_, _| {
        vec![ah_agent_activity::Signal::AgentExited]
    });
    // A supervised session's exit 0 is published as a wait for the manager
    // (Agent Session Supervision SS-15): the wait's events precede the status.
    let terminal_end = settle_terminal_status(
        result.exit_status.code,
        result.exit_status.signaled,
        passthrough_stopped_because.get().copied(),
        args.supervision.serves_supervised_launch(),
        terminal_status_sink.as_ref(),
    );
    if let Some(forwarder) = &event_forwarder {
        // The recording is closed by now; what was only for it (a ledger
        // projection, the rebuild report) goes nowhere else.
        for event in exit_state.into_iter().filter(|event| !is_recording_only(event)) {
            forwarder.send(event, "exit activity state").await;
        }
        for event in terminal_end.events(chrono::Utc::now().timestamp_millis() as u64) {
            forwarder.send(event, "terminal status event").await;
        }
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
