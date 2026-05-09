// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server side of the TaskManager RPC over the control socket.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_core::control_plane_wire::{
    CleanupArenaWorkspaceResponse, CleanupWorkspaceResponse, ClearTaskResponse, ControlRequest,
    ControlResponse, GetInitialTasksResponse, LaunchCommandsResponse, LaunchTaskResponse,
    PrepareSessionResponse, PrepareWorkspaceResponse, RegisterExternalSessionResponse,
    SaveDraftResponse, SetMcpConfigPathResponse, StopTaskResponse, SubscribeAckResponse,
    TaskEventPush,
};
use ah_core::task_manager::{
    PreparedSession, SaveDraftResult, TaskLaunchParams, TaskLaunchResult, TaskManager,
    TaskStopResult,
};
use ah_core::workspace_prep::{
    PrepareWorkspaceRequestPayload, PreparedWorkspace, cleanup_workspace_local,
    prepare_workspace_local,
};
use ah_domain_types::AgentChoice;
use anyhow::Result;
use tokio::io::AsyncReadExt;
use tokio::net::UnixStream;
use tokio::sync::Mutex;
use tokio::sync::broadcast::error::RecvError;
use tracing::{debug, warn};

#[cfg(unix)]
pub async fn serve_control_socket<TM: TaskManager + ?Sized + 'static>(
    task_manager: Arc<TM>,
    stream: UnixStream,
) -> Result<()> {
    let (mut reader, writer) = stream.into_split();
    let writer = Arc::new(Mutex::new(writer));
    let next_subscription_id = Arc::new(AtomicU64::new(1));

    loop {
        let req = match read_request(&mut reader).await {
            Ok(req) => req,
            Err(err) if matches!(err.kind(), std::io::ErrorKind::UnexpectedEof) => {
                debug!("control socket peer closed");
                return Ok(());
            }
            Err(err) => {
                warn!(?err, "control socket read failed; closing");
                return Ok(());
            }
        };

        dispatch(
            req,
            task_manager.clone(),
            writer.clone(),
            next_subscription_id.clone(),
        )
        .await;
    }
}

async fn read_request<R>(reader: &mut R) -> std::io::Result<ControlRequest>
where
    R: AsyncReadExt + Unpin,
{
    ControlRequest::read_from(reader).await
}

async fn dispatch<TM: TaskManager + ?Sized + 'static>(
    req: ControlRequest,
    tm: Arc<TM>,
    writer: Arc<Mutex<tokio::net::unix::OwnedWriteHalf>>,
    next_subscription_id: Arc<AtomicU64>,
) {
    match req {
        ControlRequest::Ping(id) => {
            send(&writer, ControlResponse::Pong(id)).await;
        }
        ControlRequest::LaunchTask(r) => {
            let id = r.request_id;
            let params: TaskLaunchParams = match serde_json::from_slice(&r.params_json) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::decode_error(id, &format!("decode TaskLaunchParams: {e}")),
                    )
                    .await;
                    return;
                }
            };
            let result: TaskLaunchResult = tm.launch_task(params).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode TaskLaunchResult: {e}")),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::LaunchTask(LaunchTaskResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::GetInitialTasks(r) => {
            let id = r.request_id;
            let (drafts, executions) = tm.get_initial_tasks().await;
            let drafts_json = match serde_json::to_vec(&drafts) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode drafts: {e}")),
                    )
                    .await;
                    return;
                }
            };
            let executions_json = match serde_json::to_vec(&executions) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode executions: {e}")),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::GetInitialTasks(GetInitialTasksResponse {
                    request_id: id,
                    drafts_json,
                    executions_json,
                }),
            )
            .await;
        }
        ControlRequest::SaveDraftTask(r) => {
            let id = r.request_id;
            let draft_id = match std::str::from_utf8(&r.draft_id) {
                Ok(s) => s.to_string(),
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::decode_error(id, &format!("decode draft_id: {e}")),
                    )
                    .await;
                    return;
                }
            };
            let description = String::from_utf8_lossy(&r.description).to_string();
            let repository = String::from_utf8_lossy(&r.repository).to_string();
            let branch = String::from_utf8_lossy(&r.branch).to_string();
            let models: Vec<AgentChoice> = match serde_json::from_slice(&r.models_json) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::decode_error(id, &format!("decode models: {e}")),
                    )
                    .await;
                    return;
                }
            };
            let result: SaveDraftResult =
                tm.save_draft_task(&draft_id, &description, &repository, &branch, &models).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode SaveDraftResult: {e}")),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::SaveDraftTask(SaveDraftResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::StopTask(r) => {
            let id = r.request_id;
            let task_id = String::from_utf8_lossy(&r.task_id).to_string();
            let result: TaskStopResult = tm.stop_task(&task_id).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode TaskStopResult: {e}")),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::StopTask(StopTaskResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::ClearTask(r) => {
            let id = r.request_id;
            let task_id = String::from_utf8_lossy(&r.task_id).to_string();
            let result: TaskStopResult = tm.clear_task(&task_id).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode TaskStopResult: {e}")),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::ClearTask(ClearTaskResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::SetMcpConfigPath(r) => {
            let id = r.request_id;
            let mcp = if r.is_some {
                Some(String::from_utf8_lossy(&r.mcp_config_path).to_string())
            } else {
                None
            };
            tm.set_mcp_config_path(mcp);
            send(
                &writer,
                ControlResponse::SetMcpConfigPath(SetMcpConfigPathResponse { request_id: id }),
            )
            .await;
        }
        ControlRequest::SubscribeTaskEvents(r) => {
            let id = r.request_id;
            let task_id = String::from_utf8_lossy(&r.task_id).to_string();
            let subscription_id = next_subscription_id.fetch_add(1, Ordering::SeqCst);
            let mut rx = tm.task_events_receiver(&task_id);
            send(
                &writer,
                ControlResponse::SubscribeTaskEventsAck(SubscribeAckResponse {
                    request_id: id,
                    subscription_id,
                }),
            )
            .await;
            let writer_for_task = writer.clone();
            tokio::spawn(async move {
                loop {
                    match rx.recv().await {
                        Ok(event) => {
                            let event_json = match serde_json::to_vec(&event) {
                                Ok(v) => v,
                                Err(e) => {
                                    warn!(?e, "encode SessionEvent for push failed");
                                    continue;
                                }
                            };
                            if !try_send(
                                &writer_for_task,
                                ControlResponse::TaskEvent(TaskEventPush {
                                    subscription_id,
                                    event_json,
                                }),
                            )
                            .await
                            {
                                break;
                            }
                        }
                        Err(RecvError::Lagged(_)) => {
                            if !try_send(&writer_for_task, ControlResponse::lagged(subscription_id))
                                .await
                            {
                                break;
                            }
                        }
                        Err(RecvError::Closed) => break,
                    }
                }
            });
        }
        ControlRequest::RegisterExternalSession(r) => {
            let id = r.request_id;
            let session_id = String::from_utf8_lossy(&r.session_id).to_string();
            let mux_kind = String::from_utf8_lossy(&r.mux_kind).to_string();
            let window_ref = String::from_utf8_lossy(&r.window_ref).to_string();
            let pane_ref = String::from_utf8_lossy(&r.pane_ref).to_string();
            let agent_choice: AgentChoice = match serde_json::from_slice(&r.agent_choice_json) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::decode_error(id, &format!("decode AgentChoice: {e}")),
                    )
                    .await;
                    return;
                }
            };
            let result = tm
                .register_external_session(
                    session_id,
                    r.agent_pid,
                    mux_kind,
                    window_ref,
                    pane_ref,
                    agent_choice,
                )
                .await;
            let error_bytes = match result {
                Ok(()) => Vec::new(),
                Err(e) => e.into_bytes(),
            };
            send(
                &writer,
                ControlResponse::RegisterExternalSession(RegisterExternalSessionResponse {
                    request_id: id,
                    error: error_bytes,
                }),
            )
            .await;
        }
        ControlRequest::PrepareSession(r) => {
            let id = r.request_id;
            let params: TaskLaunchParams = match serde_json::from_slice(&r.params_json) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::decode_error(id, &format!("decode TaskLaunchParams: {e}")),
                    )
                    .await;
                    return;
                }
            };
            let result: Result<PreparedSession, String> = tm.prepare_session(params).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(
                            id,
                            &format!("encode PreparedSession result: {e}"),
                        ),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::PrepareSession(PrepareSessionResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::CleanupArenaWorkspace(r) => {
            let id = r.request_id;
            let session_id = String::from_utf8_lossy(&r.session_id).to_string();
            let result: Result<(), String> = tm.cleanup_arena_workspace(&session_id).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(
                            id,
                            &format!("encode cleanup_arena_workspace result: {e}"),
                        ),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::CleanupArenaWorkspace(CleanupArenaWorkspaceResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::LaunchCommands(r) => {
            let id = r.request_id;
            let params: TaskLaunchParams = match serde_json::from_slice(&r.params_json) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::decode_error(id, &format!("decode TaskLaunchParams: {e}")),
                    )
                    .await;
                    return;
                }
            };
            let commands = tm.launch_commands(&params);
            let commands_json = match serde_json::to_vec(&commands) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(id, &format!("encode launch commands: {e}")),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::LaunchCommands(LaunchCommandsResponse {
                    request_id: id,
                    commands_json,
                }),
            )
            .await;
        }
        ControlRequest::PrepareWorkspace(r) => {
            // M13d (N4a/N4b/N4c): in local mode, dispatch to the
            // existing `ah agent workspace prepare` subprocess via
            // `prepare_workspace_local`. Remote mode is deferred to a
            // follow-up milestone (N4g) since the remote `ah serve`
            // contract for prepare-workspace is not yet defined.
            let id = r.request_id;
            let payload: PrepareWorkspaceRequestPayload =
                match serde_json::from_slice(&r.payload_json) {
                    Ok(v) => v,
                    Err(e) => {
                        send(
                            &writer,
                            ControlResponse::decode_error(
                                id,
                                &format!("decode PrepareWorkspaceRequestPayload: {e}"),
                            ),
                        )
                        .await;
                        return;
                    }
                };
            let result: Result<PreparedWorkspace, String> = prepare_workspace_local(&payload).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(
                            id,
                            &format!("encode PreparedWorkspace result: {e}"),
                        ),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::PrepareWorkspace(PrepareWorkspaceResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
        ControlRequest::CleanupWorkspace(r) => {
            let id = r.request_id;
            let cleanup_token = String::from_utf8_lossy(&r.cleanup_token).to_string();
            let exec_path =
                std::path::PathBuf::from(String::from_utf8_lossy(&r.exec_path).to_string());
            let result: Result<(), String> =
                cleanup_workspace_local(&cleanup_token, &exec_path).await;
            let result_json = match serde_json::to_vec(&result) {
                Ok(v) => v,
                Err(e) => {
                    send(
                        &writer,
                        ControlResponse::internal(
                            id,
                            &format!("encode CleanupWorkspace result: {e}"),
                        ),
                    )
                    .await;
                    return;
                }
            };
            send(
                &writer,
                ControlResponse::CleanupWorkspace(CleanupWorkspaceResponse {
                    request_id: id,
                    result_json,
                }),
            )
            .await;
        }
    }
}

async fn send(writer: &Arc<Mutex<tokio::net::unix::OwnedWriteHalf>>, response: ControlResponse) {
    let mut guard = writer.lock().await;
    if let Err(err) = response.write_to(&mut *guard).await {
        warn!(?err, "control socket write failed");
    }
}

async fn try_send(
    writer: &Arc<Mutex<tokio::net::unix::OwnedWriteHalf>>,
    response: ControlResponse,
) -> bool {
    let mut guard = writer.lock().await;
    response.write_to(&mut *guard).await.is_ok()
}
