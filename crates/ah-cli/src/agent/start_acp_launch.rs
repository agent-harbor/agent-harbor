// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An ACP launch: preparing the direct ACP session and running the agent
//! with its task-manager socket forwarding.
//!
//! Moved out of `start.rs` unchanged to keep it within the repository's
//! file-size limit.

use super::*;

impl AgentStartArgs {
    pub(super) async fn prepare_direct_acp_session_launch(
        mut acp_command: AcpLaunchCommand,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<(AcpLaunchCommand, Vec<(String, String)>)> {
        let mut agent_env_vars = config.env_vars.clone();
        ah_agents::acp::AcpAgent::prepare_grok_acp_session_launch(
            &mut acp_command,
            config,
            &mut agent_env_vars,
        )
        .await
        .map_err(|error| anyhow::anyhow!("Failed to prepare ACP agent launch: {error}"))?;

        Ok((acp_command, agent_env_vars))
    }

    /// Run an ACP agent with task manager socket forwarding.
    ///
    /// This is used when `--task-manager-socket` is provided. Instead of exec'ing
    /// the agent directly, we spawn an AcpAgentSession and forward events to the socket.
    pub(super) async fn run_acp_with_socket_forwarding(
        &self,
        config: AgentLaunchConfig,
        prepared_workspace: Option<&ah_fs_snapshots_traits::PreparedWorkspace>,
    ) -> anyhow::Result<()> {
        use ah_agents::AcpSessionConfig;
        use ah_core::task_manager::SessionEvent;
        use ah_core::task_manager_ipc::connect as ipc_connect;
        use ah_core::task_manager_wire::{
            RUNNER_PROTOCOL_VERSION_CURRENT, RegisterRunnerPayload, TaskManagerMessage,
        };
        use ah_domain_types::{AgentActivitySink, AgentActivitySource};

        // This process runs the ACP agent itself (`AcpAgentSession`), in a
        // process group of the agent's own, which none of the signals that
        // end this launcher reaches (the executor's retirement of the launch,
        // the recorder's termination of its PTY child, a hang-up). So a
        // launcher told to terminate retires the agent's group first:
        // SIGTERM, a second's grace, SIGKILL (`specs/REST-Service/API.md`
        // § "Task-level Pause / Resume / Stop"). Installed before the agent is
        // spawned, so its startup is covered too.
        if let Err(error) = ah_agents::agent_process_group::retire_agents_on_termination_signals() {
            tracing::warn!(
                %error,
                "Could not install ACP agent retirement on termination signals"
            );
        }

        let socket_path = self.task_manager_socket.as_ref().unwrap();
        // Use the passed session ID, or generate a new one if not provided
        let session_id = self
            .session_id
            .clone()
            .unwrap_or_else(|| format!("acp-session-{}", uuid::Uuid::new_v4()));

        info!(
            session_id = %session_id,
            socket_path = %socket_path.display(),
            "Starting ACP agent with task manager socket forwarding"
        );

        // Connect to the task manager socket
        let mut socket = ipc_connect(socket_path)
            .await
            .context("Failed to connect to task manager socket")?;

        // Register this ACP runner before sending events. Consumers still accept
        // the legacy raw session-id opener, but the versioned frame is the
        // durable daemon/runner protocol and preserves resume metadata.
        write_task_manager_message_bounded(
            &mut socket,
            &TaskManagerMessage::RegisterRunner(RegisterRunnerPayload {
                session_id: session_id.as_bytes().to_vec(),
                runner_protocol_version: RUNNER_PROTOCOL_VERSION_CURRENT,
                last_event_seq: 0,
            }),
        )
        .await
        .context("Failed to write task-manager runner registration")?;

        let (mut primary_socket_reader, writer) = tokio::io::split(socket);

        // Get the ACP agent command from config
        let acp_command = config
            .acp_stdio_command
            .clone()
            .ok_or_else(|| anyhow::anyhow!("No ACP agent command configured"))?;
        let (acp_command, agent_env_vars) =
            Self::prepare_direct_acp_session_launch(acp_command, &config).await?;

        // Build sandbox configuration from CLI arguments if sandbox mode is enabled.
        // This configuration is passed to the TerminalCommandExecutor which wraps
        // terminal commands (like `terminal/executeCommand` requests from the ACP agent)
        // with `ah sandbox` to enforce isolation.
        let sandbox_config = if self.sandboxed() {
            // The resolved spec's network, nesting and writable paths.
            let settings = &self.sandbox_settings;
            Some(SandboxConfig {
                allow_network: settings.allow_network,
                containers: settings.containers,
                vm: settings.vm,
                allow_kvm: settings.allow_kvm,
                rw_paths: settings.rw_paths.clone(),
                ..SandboxConfig::default()
            })
        } else {
            None
        };

        // Create ACP session configuration
        let session_config = AcpSessionConfig {
            agent_command: acp_command.clone(),
            workspace_dir: Some(config.working_dir.clone()),
            session_socket_dir: ah_agents::default_session_socket_dir(),
            sandbox_config,
            initial_prompt: config.prompt.clone(),
            protocol_version: 1,
            pty_cols: 120,
            pty_rows: 40,
            session_socket_grace_period_ms: 5000,
            backlog_size: 0,
            event_cache_size: 0,
            task_manager_socket: self.task_manager_socket.clone(),
            agent_env_vars,
        };

        // Create and start ACP session
        info!("Creating AcpAgentSession with config: {:?}", session_config);
        let mut session = ah_agents::AcpAgentSession::new(session_id.clone(), session_config)
            .context("Failed to create ACP session")?;
        info!("AcpAgentSession created successfully");

        // ACP EndTurn is repromptable by default. A direct non-interactive
        // launch has deliberately disabled the reverse prompt subscriber, so
        // make its first completed turn terminal; interactive launches retain
        // the process for durable follow-up delivery.
        session.set_terminate_after_turn(self.non_interactive && config.prompt.is_some());
        // Only an explicit request selects a model; otherwise the bridge keeps
        // the agent's own default (specs/Model-Selection.md). The one model
        // Agent Harbor pins itself (`remote_proxy_model`) is not a request, so a
        // bridge without model selection may keep its own.
        session.set_initial_model_is_pinned(
            [
                &self.model,
                &self.claude_model,
                &self.codex_model,
                &self.gemini_model,
                &self.grok_model,
                &self.muse_model,
                &self.zcode_model,
                &self.minimax_code_model,
                &self.copilot_model,
            ]
            .iter()
            .all(|model| {
                model
                    .as_deref()
                    .is_none_or(|value| value.trim().is_empty() || value == "default")
            }),
        );
        session.set_initial_model(
            config
                .model
                .clone()
                .filter(|model| !model.trim().is_empty() && model != "default"),
        );

        // Drive the session's terminal/fs routing via the single `CommandRedirect`
        // DECISION rather than only the ambient env. The parent (`ah ssh` /
        // `ah task`) built one `CommandRedirect::Remote` and serialized its
        // command-exec socket into this subprocess's env (via
        // `CommandRedirect::agent_env`); we reconstruct the same decision here and
        // hand it to the session so the terminal/create + fs/read|write handlers
        // are steered by the redirect object. The env remains the transport (the
        // command-trace shim protocol is env-based) and the session's own
        // resolver still falls back to the same var, so behavior is unchanged for
        // `Local` — this centralizes the decision, it does not move the transport.
        let command_redirect = ah_running_agent::CommandRedirect::from_agent_env();
        if command_redirect != ah_running_agent::CommandRedirect::Local {
            info!(
                ?command_redirect,
                "ACP session command routing driven by CommandRedirect"
            );
        }
        session.set_command_redirect(command_redirect);

        // Create channel for events
        let (event_tx, mut event_rx) =
            tokio::sync::mpsc::unbounded_channel::<(String, SessionEvent)>();

        // Spawn background task to write to socket. We store the handle so we can
        // await it after the session ends to ensure all events are flushed.
        let mut writer = writer;
        let socket_writer_task = tokio::spawn(async move {
            while let Some((sid, event)) = event_rx.recv().await {
                if let Some(session_event) = task_event_to_session_event(&sid, &event) {
                    let msg = TaskManagerMessage::SessionEvent(session_event);
                    write_task_manager_message_bounded(&mut writer, &msg).await?;
                }
            }

            // Flush every event and then announce the producer drain. The task
            // manager treats that barrier as the publication point: only then
            // can it know that the last status frame is the process-exit status
            // rather than an earlier turn-level failure.
            //
            // `finish_producer_stream` sends the explicit
            // `TaskManagerMessage::ProducerDrained` frame *and* attempts the
            // transport half-close, because a Windows named pipe cannot
            // half-close at all and a task manager predating the frame only
            // understands EOF.
            match tokio::time::timeout(
                TASK_MANAGER_SOCKET_WRITE_TIMEOUT,
                ah_core::task_manager_wire::finish_producer_stream(&mut writer),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!(
                        "task-manager producer drain timed out after {} seconds",
                        TASK_MANAGER_SOCKET_WRITE_TIMEOUT.as_secs()
                    ),
                )),
            }
        });

        // Create simple sink that sends to channel
        struct ChannelSink {
            tx: tokio::sync::mpsc::UnboundedSender<(String, SessionEvent)>,
        }

        impl AgentActivitySink<SessionEvent> for ChannelSink {
            fn on_event(&mut self, session_id: &str, event: &SessionEvent) -> bool {
                self.tx.send((session_id.to_string(), event.clone())).is_ok()
            }

            fn on_session_ended(&mut self, _session_id: &str, _exit_code: Option<i32>) {
                // Channel will be dropped when sink is dropped
            }
        }

        // If workspace was provisioned by the agent, emit WorkspacePrepared so
        // the REST executor (and test harness) learns the actual branch path.
        if let Some(ws) = prepared_workspace {
            let working_copy = match ws.working_copy {
                ah_domain_types::WorkingCopyMode::CowOverlay => "overlay",
                ah_domain_types::WorkingCopyMode::Worktree => "worktree",
                ah_domain_types::WorkingCopyMode::InPlace => "in_place",
                ah_domain_types::WorkingCopyMode::Isolated => "isolated",
            };
            let provider = format!("{:?}", ws.provider).to_lowercase();
            let _ = event_tx.send((
                session_id.clone(),
                SessionEvent::WorkspacePrepared {
                    working_dir: ws.exec_path.clone(),
                    working_copy: working_copy.to_string(),
                    provider,
                    ts: chrono::Utc::now(),
                },
            ));
            info!(
                "Emitted WorkspacePrepared event for branch path: {}",
                ws.exec_path.display()
            );

            // Record the resolved provider (and, for a bound clone, its dataset)
            // onto the session row. `register_launch` wrote the row before this
            // clone existed and set a provider only for a `--branch` launch, so
            // without this an auto/isolated launch read back as `in_place` and a
            // safe isolated run could not be told from one editing the host
            // checkout. See `crate::run_sessions::RunSessions::record_workspace`
            // and issues/2026-11-01-ah-session-show-labels-an-isolated-mount-over-clone-as-provider-in-place.org.
            let record = self.acp_workspace_record(ws);
            if let Some(runs) = crate::run_sessions::RunSessions::open(&session_id).await {
                runs.record_workspace(&record).await;
            }
        }

        // Attach the forwarding sink
        let sink = Box::new(ChannelSink { tx: event_tx });
        session.attach_sink(sink);

        // Start the session
        info!("Starting ACP session...");
        // Held permission gates and interrupts (`ah_agents::turn_control`):
        // opened before the session starts, as the first prompt goes then.
        let mut turn_control =
            ah_agents::turn_control::open(&session, socket_path, &session_id).await;

        if let Err(error) = session.start().await {
            session.detach_sinks();
            drop(session);
            drop(primary_socket_reader);
            match socket_writer_task.await {
                Ok(Ok(())) => {}
                Ok(Err(writer_error)) => {
                    tracing::warn!(%writer_error, "Socket writer failed during ACP startup cleanup");
                }
                Err(writer_error) => {
                    tracing::warn!(%writer_error, "Socket writer task failed during ACP startup cleanup");
                }
            }
            return Err(error).context("Failed to start ACP session");
        }
        info!("ACP session started, waiting for completion or follow-up prompts...");

        let (prompt_tx, mut prompt_rx) =
            tokio::sync::mpsc::channel::<DirectSocketPrompt>(ACP_PROMPT_QUEUE_CAPACITY);
        let socket_reader_task = if direct_acp_structured_prompt_enabled(
            self.non_interactive,
            self.prompt.is_some(),
        ) {
            // Structured follow-up prompts travel on a dedicated reverse channel.
            // Register only after the ACP session has started: registration is the
            // readiness signal observed by the task manager, so it must not be
            // visible while there is not yet a consumer capable of dispatching a
            // frame through `session.send_prompt`.
            let prompt_socket = async {
                let mut prompt_socket = ah_core::task_manager_ipc::connect_trusted(socket_path)
                    .await
                    .context("connect structured-prompt subscriber socket")?;
                write_prompt_subscriber_registration(&mut prompt_socket, &session_id)
                    .await
                    .context("write structured-prompt registration")?;
                match tokio::time::timeout(
                    TASK_MANAGER_SOCKET_READ_TIMEOUT,
                    TaskManagerMessage::read_from(&mut prompt_socket),
                )
                .await
                {
                    Ok(Ok(TaskManagerMessage::PromptSubscriberReady(1))) => {}
                    Ok(Ok(other)) => {
                        anyhow::bail!("unexpected structured-prompt readiness frame: {other:?}")
                    }
                    Ok(Err(error)) => return Err(error.into()),
                    Err(_) => anyhow::bail!("structured-prompt readiness timed out"),
                }
                anyhow::Ok(prompt_socket)
            }
            .await;
            match prompt_socket {
                Err(error) => {
                    // This launcher has no viewer, so the reverse socket is
                    // its only possible follow-up source. Continuing after a
                    // failed registration would leave a headless ACP process
                    // alive after EndTurn with no way to prompt it again.
                    tracing::error!(
                        session_id = %session_id,
                        %error,
                        "Structured-prompt reverse channel unavailable"
                    );
                    drop(prompt_tx);
                    let stop_result = session.stop().await;
                    session.detach_sinks();
                    drop(session);
                    drop(primary_socket_reader);
                    match socket_writer_task.await {
                        Ok(Ok(())) => {}
                        Ok(Err(writer_error)) => {
                            tracing::warn!(%writer_error, "Socket writer failed during prompt setup cleanup");
                        }
                        Err(writer_error) => {
                            tracing::warn!(%writer_error, "Socket writer task failed during prompt setup cleanup");
                        }
                    }
                    return match stop_result {
                        Ok(()) => Err(error).context("establish structured-prompt reverse channel"),
                        Err(stop_error) => Err(error).context(format!(
                            "establish structured-prompt reverse channel; stopping the started ACP session also failed: {stop_error}"
                        )),
                    };
                }
                Ok(mut prompt_socket) => {
                    // Spawn a task that reads control frames from the dedicated prompt socket
                    // and forwards SendPrompt requests into a channel. The launcher's main
                    // task drains the channel and dispatches into `session.send_prompt`.
                    // This is the back half of `TaskManager::send_prompt`: successful reads
                    // are dispatched through the ACP session's structured prompt API.
                    let session_id_for_socket_reader = session_id.clone();
                    let replay_cache =
                        ah_core::structured_prompt::PromptOperationReplayCache::default();
                    let socket_reader_task = tokio::spawn(async move {
                        loop {
                            let frame = tokio::time::timeout(
                                TASK_MANAGER_SOCKET_READ_TIMEOUT,
                                TaskManagerMessage::read_from(&mut prompt_socket),
                            )
                            .await;
                            match frame {
                                Ok(Ok(TaskManagerMessage::SendPromptOperation(operation))) => {
                                    let operation_id =
                                        match String::from_utf8(operation.operation_id) {
                                            Ok(id) if !id.is_empty() => id,
                                            _ => break,
                                        };
                                    let prompt = operation.prompt;
                                    let outcome = match replay_cache
                                        .classify(&operation_id, &prompt)
                                    {
                                        ah_core::structured_prompt::PromptOperationReplay::Completed(
                                            outcome,
                                        ) => outcome,
                                        ah_core::structured_prompt::PromptOperationReplay::PayloadConflict => {
                                            ah_core::structured_prompt::PromptWriteOutcome::Ambiguous(
                                                format!(
                                                    "stable operation {operation_id} was replayed with a different prompt"
                                                ),
                                            )
                                        }
                                        ah_core::structured_prompt::PromptOperationReplay::Fresh => {
                                            let text = match std::str::from_utf8(&prompt) {
                                                Ok(text) => text.to_string(),
                                                Err(_) => break,
                                            };
                                            let (completed, completion) =
                                                tokio::sync::oneshot::channel();
                                            let queued = tokio::time::timeout(
                                                ACP_PROMPT_QUEUE_TIMEOUT,
                                                prompt_tx.send(DirectSocketPrompt {
                                                    operation_id: operation_id.clone(),
                                                    text,
                                                    completed,
                                                }),
                                            )
                                            .await;
                                            let outcome = match queued {
                                                Ok(Ok(())) => match tokio::time::timeout(
                                                    ACP_PROMPT_DISPATCH_TIMEOUT
                                                        + std::time::Duration::from_secs(1),
                                                    completion,
                                                )
                                                .await
                                                {
                                                    Ok(Ok(Ok(()))) => ah_core::structured_prompt::PromptWriteOutcome::Accepted,
                                                    Ok(Ok(Err(error))) => ah_core::structured_prompt::PromptWriteOutcome::Ambiguous(error),
                                                    Ok(Err(_)) => ah_core::structured_prompt::PromptWriteOutcome::Ambiguous(
                                                        "ACP dispatch loop closed".to_string(),
                                                    ),
                                                    Err(_) => ah_core::structured_prompt::PromptWriteOutcome::Ambiguous(
                                                        "ACP dispatch completion timed out".to_string(),
                                                    ),
                                                },
                                                Ok(Err(_)) => ah_core::structured_prompt::PromptWriteOutcome::ExplicitlyRejected(
                                                    "ACP dispatch queue closed before enqueue".to_string(),
                                                ),
                                                Err(_) => ah_core::structured_prompt::PromptWriteOutcome::ExplicitlyRejected(
                                                    "ACP dispatch queue timed out before enqueue".to_string(),
                                                ),
                                            };
                                            replay_cache.record(
                                                &operation_id,
                                                &prompt,
                                                &outcome,
                                            );
                                            outcome
                                        }
                                    };
                                    let (ack_status, ack_detail) = outcome.acknowledgement_fields();
                                    let ack = TaskManagerMessage::PromptDeliveryAck(
                                        ah_core::task_manager_wire::PromptDeliveryAckPayload {
                                            operation_id: operation_id.into_bytes(),
                                            accepted: ack_status,
                                            detail: ack_detail,
                                        },
                                    );
                                    if write_task_manager_message_bounded(&mut prompt_socket, &ack)
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Ok(Ok(other)) => {
                                    tracing::trace!(
                                        session_id = %session_id_for_socket_reader,
                                        ?other,
                                        "Ignoring non-SendPrompt frame on launcher socket reader"
                                    );
                                }
                                Ok(Err(e)) => {
                                    if e.kind() != std::io::ErrorKind::UnexpectedEof {
                                        tracing::debug!(
                                            session_id = %session_id_for_socket_reader,
                                            error = %e,
                                            "Task-manager socket reader exited"
                                        );
                                    }
                                    break;
                                }
                                Err(_) => {
                                    tracing::debug!(
                                        session_id = %session_id_for_socket_reader,
                                        "Task-manager prompt socket read timed out"
                                    );
                                    break;
                                }
                            }
                        }
                    });
                    Some(socket_reader_task)
                }
            }
        } else {
            // REST-created direct sessions are one-turn noninteractive
            // launches. Leaving this sender alive would not advertise a
            // socket, but dropping it also makes the disabled state explicit.
            drop(prompt_tx);
            None
        };

        // An **empty start**'s role prompt rides its first follow-up. The
        // specification's `assembly` channel prepends the role's instructions
        // "to the initial user turn"; a session started empty has not had one
        // yet, so its initial user turn is the first `ah session prompt`. Taken
        // once — `take()` — so the second prompt is an ordinary prompt and the
        // role is not restated on every turn.
        let mut role_preamble = self.role_preamble_for_first_follow_up()?;
        if let Some(reporting) =
            crate::sub_session_reporting::pending_preamble(&config, &self.ah_lib)?
        {
            role_preamble = Some(match role_preamble {
                Some(role) => format!("{role}\n\n{reporting}"),
                None => reporting,
            });
        }

        // Drive the session until it ends, while concurrently dispatching any
        // SendPrompt frames that arrive from the task manager.
        let prompt_channel_open = socket_reader_task.is_some();
        let session_result = loop {
            tokio::select! {
                biased;
                prompt = prompt_rx.recv(), if prompt_channel_open => {
                    match prompt {
                        Some(mut prompt) => {
                            prompt.text = Self::prepend_role_preamble(
                                &mut role_preamble,
                                &prompt.text,
                            );
                            if let Err(error) = dispatch_direct_socket_prompt(&mut session, prompt).await {
                                tracing::error!(
                                    session_id = %session_id,
                                    %error,
                                    "Failed to dispatch SendPrompt into ACP session; revoking subscriber"
                                );
                                break Err(error);
                            }
                        }
                        None => {
                            // This direct launcher has no viewer. Once its only
                            // follow-up source disappears it must revoke the
                            // lease and stop the ACP child instead of becoming
                            // a headless process that can never be prompted.
                            // Give a simultaneously exiting child a short
                            // chance to publish its authoritative status so a
                            // normal two-socket teardown is not mislabeled.
                            match tokio::time::timeout(
                                std::time::Duration::from_millis(250),
                                session.run_until_ended(),
                            )
                            .await
                            {
                                Ok(result) => break result.context("ACP session failed"),
                                Err(_) => break Err(anyhow::anyhow!(
                                    "structured-prompt source closed while ACP session was running"
                                )),
                            }
                        }
                    }
                }
                control = ah_agents::turn_control::next(&mut turn_control) => {
                    ah_agents::turn_control::apply(&mut session, control).await;
                }
                res = session.run_until_ended() => {
                    // Successful turns remain repromptable. Process termination
                    // or a failed turn ends this consumer so the owner publishes
                    // its terminal report and monitor notification.
                    break res.context("ACP session failed");
                }
            }
        };

        drop(turn_control);

        if session_result.is_ok() {
            info!("ACP session completed");
        } else if let Err(error) = session.stop().await {
            tracing::warn!(%error, "Failed to stop ACP session after run failure");
        }

        // Explicitly detach sinks to close the channel sender.
        // The sinks field is Arc<Mutex<Vec<...>>> so dropping the session alone
        // won't close the channel because spawned tasks hold references to the Arc.
        // By calling detach_sinks(), we clear the sinks vector which drops our
        // ChannelSink, closing the channel and allowing the socket writer task to exit.
        session.detach_sinks();
        drop(session);

        // First flush every recorder event, then wait until the task manager has
        // applied the terminal status. Only after that authoritative lifecycle
        // point may the dedicated prompt connection disappear. This prevents an
        // externally visible Running-without-subscriber interval after exit.
        let writer_result = match socket_writer_task.await {
            Ok(result) => result
                .map_err(anyhow::Error::from)
                .context("flush terminal ACP session events to the task manager"),
            Err(error) => {
                Err(anyhow::Error::from(error).context("task-manager socket writer task failed"))
            }
        };
        let prompt_shutdown_result = match socket_reader_task {
            Some(socket_reader_task) if writer_result.is_ok() => {
                revoke_prompt_subscriber_after_terminal_publication(
                    &mut primary_socket_reader,
                    socket_reader_task,
                )
                .await
            }
            Some(socket_reader_task) => abort_prompt_socket_reader(socket_reader_task).await,
            None => Ok(()),
        };
        drop(primary_socket_reader);

        let socket_shutdown_result = match (writer_result, prompt_shutdown_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(error), Ok(())) => Err(error),
            (Ok(()), Err(error)) => Err(error),
            (Err(error), Err(prompt_error)) => Err(error.context(format!(
                "structured-prompt subscriber shutdown also failed: {prompt_error:#}"
            ))),
        };
        match (session_result, socket_shutdown_result) {
            (Ok(()), Ok(())) => {}
            (Err(error), Ok(())) => return Err(error),
            (Ok(()), Err(error)) => return Err(error),
            (Err(error), Err(shutdown_error)) => {
                return Err(error.context(format!(
                    "task-manager socket shutdown also failed: {shutdown_error:#}"
                )));
            }
        }

        info!(session_id = %session_id, "ACP session completed, all events flushed");

        Ok(())
    }
}
