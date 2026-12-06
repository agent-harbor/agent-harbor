// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client side of the TaskManager RPC over the control socket.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_core::control_plane_wire::{
    CleanupArenaWorkspaceRequest, CleanupWorkspaceRequest, ClearTaskRequest, ControlRequest,
    ControlResponse, ERROR_KIND_LAGGED, ERROR_KIND_UNIMPLEMENTED, GetFleetEnrollmentsRequest,
    GetFleetTargetsRequest, GetInitialTasksRequest, GetServerConnectionsRequest,
    LaunchCommandsRequest, LaunchTaskRequest, OpenSessionSocketTunnelRequest,
    PrepareSessionRequest, PrepareWorkspaceRequest, QueueWriteWireRequest, ReconcileFleetRequest,
    RegisterExternalSessionRequest, SaveDraftRequest, SendPromptRequest, SetMcpConfigPathRequest,
    StopTaskRequest, SubscribeTaskEventsRequest,
};
use ah_core::task_manager::{
    PreparedSession, SaveDraftResult, SessionEvent, StartingPoint, TaskLaunchCommand,
    TaskLaunchParams, TaskLaunchResult, TaskManager, TaskStopResult,
};
use ah_core::workspace_prep::{PrepareWorkspaceRequestPayload, PreparedWorkspace};
use ah_domain_types::{AgentChoice, TaskExecution, TaskInfo, TaskState, WorkingCopyMode};
use ah_ipc::BoxedIpcStream;
use anyhow::Result;
use async_trait::async_trait;
use tokio::sync::{Mutex, broadcast, oneshot};
use tracing::{debug, warn};

const EVENT_CHANNEL_CAPACITY: usize = 256;

type ResponseSender = oneshot::Sender<ControlResponse>;
type WriterHalf = tokio::io::WriteHalf<BoxedIpcStream>;

struct Pending {
    inner: StdMutex<HashMap<u64, ResponseSender>>,
}

impl Pending {
    fn new() -> Self {
        Self {
            inner: StdMutex::new(HashMap::new()),
        }
    }

    fn insert(&self, id: u64, tx: ResponseSender) {
        self.inner.lock().expect("pending lock").insert(id, tx);
    }

    fn take(&self, id: u64) -> Option<ResponseSender> {
        self.inner.lock().expect("pending lock").remove(&id)
    }
}

struct EventRoutes {
    by_subscription: StdMutex<HashMap<u64, SubscriptionRoute>>,
    by_task: StdMutex<HashMap<String, broadcast::Sender<SessionEvent>>>,
    status_watchers: StdMutex<HashMap<String, tokio::sync::watch::Sender<TaskState>>>,
}

#[derive(Clone)]
struct SubscriptionRoute {
    sender: broadcast::Sender<SessionEvent>,
    task_id: String,
}

impl EventRoutes {
    fn new() -> Self {
        Self {
            by_subscription: StdMutex::new(HashMap::new()),
            by_task: StdMutex::new(HashMap::new()),
            status_watchers: StdMutex::new(HashMap::new()),
        }
    }
}

pub struct RpcTaskManager {
    writer: Arc<Mutex<WriterHalf>>,
    next_request_id: AtomicU64,
    pending: Arc<Pending>,
    events: Arc<EventRoutes>,
}

impl RpcTaskManager {
    pub async fn connect(stream: impl ah_ipc::IpcStream + 'static) -> Result<Arc<Self>> {
        let stream: BoxedIpcStream = Box::new(stream);
        let (mut reader, writer) = tokio::io::split(stream);
        let pending = Arc::new(Pending::new());
        let events = Arc::new(EventRoutes::new());

        let manager = Arc::new(Self {
            writer: Arc::new(Mutex::new(writer)),
            next_request_id: AtomicU64::new(1),
            pending: pending.clone(),
            events: events.clone(),
        });

        let pending_for_reader = pending.clone();
        let events_for_reader = events.clone();
        tokio::spawn(async move {
            loop {
                let resp = match ControlResponse::read_from(&mut reader).await {
                    Ok(resp) => resp,
                    Err(err) => {
                        if err.kind() != std::io::ErrorKind::UnexpectedEof {
                            warn!(?err, "RpcTaskManager reader: stream read error");
                        }
                        break;
                    }
                };
                route_response(resp, &pending_for_reader, &events_for_reader);
            }
        });

        Ok(manager)
    }

    fn alloc_request_id(&self) -> u64 {
        self.next_request_id.fetch_add(1, Ordering::SeqCst)
    }

    async fn send_and_await(&self, request: ControlRequest) -> Result<ControlResponse> {
        let id = request.request_id();
        let (tx, rx) = oneshot::channel();
        self.pending.insert(id, tx);

        {
            let mut writer = self.writer.lock().await;
            request.write_to(&mut *writer).await?;
        }

        match rx.await {
            Ok(resp) => Ok(resp),
            Err(_) => Err(anyhow::anyhow!(
                "RpcTaskManager: response channel closed (daemon disconnected?)"
            )),
        }
    }
}

fn route_response(resp: ControlResponse, pending: &Arc<Pending>, events: &Arc<EventRoutes>) {
    match resp {
        ControlResponse::TaskEvent(push) => {
            let route_opt = events
                .by_subscription
                .lock()
                .expect("by_subscription lock")
                .get(&push.subscription_id)
                .cloned();
            if let Some(route) = route_opt {
                match serde_json::from_slice::<SessionEvent>(&push.event_json) {
                    Ok(event) => {
                        if let SessionEvent::Status { status, .. } = &event {
                            let watcher_opt = events
                                .status_watchers
                                .lock()
                                .expect("status_watchers lock")
                                .get(&route.task_id)
                                .cloned();
                            if let Some(watcher) = watcher_opt {
                                let _ = watcher.send(*status);
                            }
                        }
                        let _ = route.sender.send(event);
                    }
                    Err(err) => {
                        warn!(?err, "RpcTaskManager: failed to decode pushed SessionEvent");
                    }
                }
            }
        }
        ControlResponse::Error(ref err) if err.kind == ERROR_KIND_LAGGED => {
            // WHY: Lagged on subscriptions has request_id == subscription_id.
            // We don't fan out a synthetic Lagged into the local broadcast
            // channel; consumers observe their own lag independently. If a
            // request-id-keyed waiter exists, route there too so a caller
            // expecting a request reply isn't stranded.
            if let Some(tx) = pending.take(err.request_id) {
                let _ = tx.send(resp);
            }
        }
        other => {
            let id = match &other {
                ControlResponse::LaunchTask(r) => r.request_id,
                ControlResponse::GetInitialTasks(r) => r.request_id,
                ControlResponse::SaveDraftTask(r) => r.request_id,
                ControlResponse::StopTask(r) => r.request_id,
                ControlResponse::ClearTask(r) => r.request_id,
                ControlResponse::SetMcpConfigPath(r) => r.request_id,
                ControlResponse::SubscribeTaskEventsAck(r) => r.request_id,
                ControlResponse::Pong(id) => *id,
                ControlResponse::Error(e) => e.request_id,
                ControlResponse::RegisterExternalSession(r) => r.request_id,
                ControlResponse::PrepareSession(r) => r.request_id,
                ControlResponse::CleanupArenaWorkspace(r) => r.request_id,
                ControlResponse::LaunchCommands(r) => r.request_id,
                ControlResponse::PrepareWorkspace(r) => r.request_id,
                ControlResponse::CleanupWorkspace(r) => r.request_id,
                ControlResponse::OpenSessionSocketTunnel(r) => r.request_id,
                ControlResponse::SendPrompt(r) => r.request_id,
                ControlResponse::ReconcileFleet(r) => r.request_id,
                ControlResponse::MintUiCredential(r) => r.request_id,
                ControlResponse::MintSessionCapability(r) => r.request_id,
                ControlResponse::GetServerConnections(r) => r.request_id,
                ControlResponse::SubscribeSessionEvents(r) => r.request_id,
                ControlResponse::UnsubscribeSessionEvents(r) => r.request_id,
                ControlResponse::GetRemoteSessions(r) => r.request_id,
                ControlResponse::GetSession(r)
                | ControlResponse::StopSession(r)
                | ControlResponse::SendSessionPrompt(r)
                | ControlResponse::GetSessionDiff(r)
                | ControlResponse::GetSessionTimeline(r)
                | ControlResponse::AttachSessionTerminal(r) => r.request_id,
                ControlResponse::GetFleetTargets(r) => r.request_id,
                ControlResponse::Desktop(r) => r.request_id,
                ControlResponse::DesktopGrants(r) => r.request_id,
                ControlResponse::MintDesktopCapability(r) => r.request_id,
                ControlResponse::DesktopRequestGrant(r) => r.request_id,
                ControlResponse::GetFleetEnrollments(r) => r.request_id,
                ControlResponse::QueueWrite(r) => r.request_id,
                ControlResponse::SessionWrite(r) => r.request_id,
                ControlResponse::MintBrowserSession(r) => r.request_id,
                ControlResponse::Dashboard(r) => r.request_id,
                ControlResponse::LaunchSupervisedSession(r) => r.request_id,
                // A dashboard push goes to a registration connection, which
                // this client never makes.
                ControlResponse::DashboardPush(_) => return,
                // This client opens no elevated subscription, so a frame of
                // one is no reply to anything it waits for.
                ControlResponse::SessionStreamFrame(_) => return,
                ControlResponse::TaskEvent(_) => unreachable!(),
            };
            if let Some(tx) = pending.take(id) {
                let _ = tx.send(other);
            }
        }
    }
}

#[async_trait]
impl TaskManager for RpcTaskManager {
    fn set_mcp_config_path(&self, mcp_config_path: Option<String>) {
        let id = self.next_request_id.fetch_add(1, Ordering::SeqCst);
        let req = ControlRequest::SetMcpConfigPath(SetMcpConfigPathRequest {
            request_id: id,
            is_some: mcp_config_path.is_some(),
            mcp_config_path: mcp_config_path.map(|s| s.into_bytes()).unwrap_or_default(),
        });
        let writer = self.writer.clone();
        let pending = self.pending.clone();
        // WHY: trait method is sync; we drop the reply but keep the pending
        // entry so the reader task removes it on arrival.
        let (tx, _rx) = oneshot::channel();
        pending.insert(id, tx);
        tokio::spawn(async move {
            let mut guard = writer.lock().await;
            if let Err(err) = req.write_to(&mut *guard).await {
                warn!(?err, "RpcTaskManager: set_mcp_config_path write failed");
            }
        });
    }

    async fn launch_task(&self, params: TaskLaunchParams) -> TaskLaunchResult {
        let id = self.alloc_request_id();
        let params_json = match serde_json::to_vec(&params) {
            Ok(v) => v,
            Err(e) => {
                return TaskLaunchResult::Failure {
                    error: format!("RpcTaskManager: encode TaskLaunchParams: {e}"),
                };
            }
        };
        let resp = self
            .send_and_await(ControlRequest::LaunchTask(LaunchTaskRequest {
                request_id: id,
                params_json,
            }))
            .await;
        match resp {
            Ok(ControlResponse::LaunchTask(r)) => {
                serde_json::from_slice(&r.result_json).unwrap_or(TaskLaunchResult::Failure {
                    error: "RpcTaskManager: malformed TaskLaunchResult JSON".to_string(),
                })
            }
            Ok(ControlResponse::Error(e)) => TaskLaunchResult::Failure {
                error: format!(
                    "RpcTaskManager: server error (kind={}): {}",
                    e.kind,
                    String::from_utf8_lossy(&e.message)
                ),
            },
            Ok(other) => TaskLaunchResult::Failure {
                error: format!(
                    "RpcTaskManager: unexpected response variant for launch_task: {other:?}"
                ),
            },
            Err(e) => TaskLaunchResult::Failure {
                error: format!("RpcTaskManager: transport error: {e}"),
            },
        }
    }

    /// Self-Hosted-Fleet M14: the daemon's connected servers and their
    /// executors as Fleet choices. A daemon that keeps no connections, or
    /// predates the request, offers the workstation alone.
    async fn fleet_target_choices(&self) -> Vec<String> {
        let id = self.alloc_request_id();
        let resp = self
            .send_and_await(ControlRequest::GetFleetTargets(GetFleetTargetsRequest {
                request_id: id,
            }))
            .await;
        let targets = match resp {
            Ok(ControlResponse::GetFleetTargets(r)) => decode_fleet_targets(&r.result_json),
            Ok(other) => Err(format!("unexpected reply to GetFleetTargets: {other:?}")),
            Err(e) => Err(format!("transport error: {e}")),
        };
        match targets {
            Ok(targets) => fleet_choices_of(&targets),
            Err(error) => {
                debug!(%error, "RpcTaskManager: no fleet targets; offering the workstation only");
                ah_core::fleet_target::fleet_choices(std::iter::empty())
            }
        }
    }

    fn task_events_receiver(&self, task_id: &str) -> broadcast::Receiver<SessionEvent> {
        let (sender, receiver) = {
            let mut by_task = self.events.by_task.lock().expect("by_task lock");
            if let Some(existing) = by_task.get(task_id) {
                let rx = existing.subscribe();
                return rx;
            }
            let (tx, rx) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
            by_task.insert(task_id.to_string(), tx.clone());
            (tx, rx)
        };

        let task_id_owned = task_id.to_string();
        let id = self.next_request_id.fetch_add(1, Ordering::SeqCst);
        let req = ControlRequest::SubscribeTaskEvents(SubscribeTaskEventsRequest {
            request_id: id,
            task_id: task_id_owned.clone().into_bytes(),
        });

        let pending = self.pending.clone();
        let events = self.events.clone();
        let writer = self.writer.clone();

        let (tx_resp, rx_resp) = oneshot::channel();
        pending.insert(id, tx_resp);

        let route = SubscriptionRoute {
            sender,
            task_id: task_id_owned,
        };

        tokio::spawn(async move {
            {
                let mut guard = writer.lock().await;
                if let Err(err) = req.write_to(&mut *guard).await {
                    warn!(?err, "RpcTaskManager: failed to send SubscribeTaskEvents");
                    return;
                }
            }
            match rx_resp.await {
                Ok(ControlResponse::SubscribeTaskEventsAck(ack)) => {
                    events
                        .by_subscription
                        .lock()
                        .expect("by_subscription lock")
                        .insert(ack.subscription_id, route);
                }
                Ok(other) => {
                    warn!(
                        ?other,
                        "RpcTaskManager: unexpected reply to SubscribeTaskEvents"
                    );
                }
                Err(_) => {
                    warn!("RpcTaskManager: SubscribeTaskEvents response dropped");
                }
            }
        });

        receiver
    }

    fn task_status_watcher(
        &self,
        task_id: &str,
    ) -> Option<tokio::sync::watch::Receiver<TaskState>> {
        let mut watchers = self.events.status_watchers.lock().expect("status_watchers lock");
        let sender = watchers.entry(task_id.to_string()).or_insert_with(|| {
            let (tx, _) = tokio::sync::watch::channel(TaskState::Running);
            tx
        });
        Some(sender.subscribe())
    }

    async fn get_initial_tasks(&self) -> (Vec<TaskInfo>, Vec<TaskExecution>) {
        let id = self.alloc_request_id();
        let resp = self
            .send_and_await(ControlRequest::GetInitialTasks(GetInitialTasksRequest {
                request_id: id,
            }))
            .await;
        match resp {
            Ok(ControlResponse::GetInitialTasks(r)) => {
                let drafts: Vec<TaskInfo> =
                    serde_json::from_slice(&r.drafts_json).unwrap_or_default();
                let executions: Vec<TaskExecution> =
                    serde_json::from_slice(&r.executions_json).unwrap_or_default();
                (drafts, executions)
            }
            _ => (Vec::new(), Vec::new()),
        }
    }

    async fn save_draft_task(
        &self,
        draft_id: &str,
        description: &str,
        repository: &str,
        branch: &str,
        models: &[AgentChoice],
    ) -> SaveDraftResult {
        let id = self.alloc_request_id();
        let models_json = match serde_json::to_vec(models) {
            Ok(v) => v,
            Err(e) => {
                return SaveDraftResult::Failure {
                    error: format!("RpcTaskManager: encode models: {e}"),
                };
            }
        };
        let resp = self
            .send_and_await(ControlRequest::SaveDraftTask(SaveDraftRequest {
                request_id: id,
                draft_id: draft_id.as_bytes().to_vec(),
                description: description.as_bytes().to_vec(),
                repository: repository.as_bytes().to_vec(),
                branch: branch.as_bytes().to_vec(),
                models_json,
            }))
            .await;
        match resp {
            Ok(ControlResponse::SaveDraftTask(r)) => serde_json::from_slice(&r.result_json)
                .unwrap_or(SaveDraftResult::Failure {
                    error: "RpcTaskManager: malformed SaveDraftResult JSON".to_string(),
                }),
            Ok(ControlResponse::Error(e)) => SaveDraftResult::Failure {
                error: format!(
                    "RpcTaskManager: server error (kind={}): {}",
                    e.kind,
                    String::from_utf8_lossy(&e.message)
                ),
            },
            Ok(other) => SaveDraftResult::Failure {
                error: format!("RpcTaskManager: unexpected reply: {other:?}"),
            },
            Err(e) => SaveDraftResult::Failure {
                error: format!("RpcTaskManager: transport error: {e}"),
            },
        }
    }

    async fn send_prompt(&self, task_id: &str, text: String) -> Result<(), String> {
        let id = self.alloc_request_id();
        let resp = self
            .send_and_await(ControlRequest::SendPrompt(SendPromptRequest {
                request_id: id,
                task_id: task_id.as_bytes().to_vec(),
                text: text.into_bytes(),
            }))
            .await
            .map_err(|e| format!("RpcTaskManager: transport error: {e}"))?;
        match resp {
            ControlResponse::SendPrompt(r) => {
                serde_json::from_slice::<Result<(), String>>(&r.result_json)
                    .map_err(|e| format!("RpcTaskManager: decode SendPrompt result: {e}"))?
            }
            ControlResponse::Error(e) if e.kind == ERROR_KIND_UNIMPLEMENTED => Err(format!(
                "Unimplemented: {}",
                String::from_utf8_lossy(&e.message)
            )),
            ControlResponse::Error(e) => Err(format!(
                "RpcTaskManager: server error (kind={}): {}",
                e.kind,
                String::from_utf8_lossy(&e.message)
            )),
            other => Err(format!("RpcTaskManager: unexpected reply: {other:?}")),
        }
    }

    async fn stop_task(&self, task_id: &str) -> TaskStopResult {
        let id = self.alloc_request_id();
        let resp = self
            .send_and_await(ControlRequest::StopTask(StopTaskRequest {
                request_id: id,
                task_id: task_id.as_bytes().to_vec(),
            }))
            .await;
        match resp {
            Ok(ControlResponse::StopTask(r)) => {
                serde_json::from_slice(&r.result_json).unwrap_or(TaskStopResult::Failure {
                    error: "RpcTaskManager: malformed TaskStopResult JSON".to_string(),
                })
            }
            Ok(ControlResponse::Error(e)) if e.kind == ERROR_KIND_UNIMPLEMENTED => {
                TaskStopResult::Failure {
                    error: format!("Unimplemented: {}", String::from_utf8_lossy(&e.message)),
                }
            }
            Ok(ControlResponse::Error(e)) => TaskStopResult::Failure {
                error: format!(
                    "RpcTaskManager: server error (kind={}): {}",
                    e.kind,
                    String::from_utf8_lossy(&e.message)
                ),
            },
            Ok(other) => TaskStopResult::Failure {
                error: format!("RpcTaskManager: unexpected reply: {other:?}"),
            },
            Err(e) => TaskStopResult::Failure {
                error: format!("RpcTaskManager: transport error: {e}"),
            },
        }
    }

    async fn clear_task(&self, task_id: &str) -> TaskStopResult {
        let id = self.alloc_request_id();
        let resp = self
            .send_and_await(ControlRequest::ClearTask(ClearTaskRequest {
                request_id: id,
                task_id: task_id.as_bytes().to_vec(),
            }))
            .await;
        match resp {
            Ok(ControlResponse::ClearTask(r)) => {
                serde_json::from_slice(&r.result_json).unwrap_or(TaskStopResult::Failure {
                    error: "RpcTaskManager: malformed TaskStopResult JSON".to_string(),
                })
            }
            Ok(ControlResponse::Error(e)) => TaskStopResult::Failure {
                error: format!(
                    "RpcTaskManager: server error (kind={}): {}",
                    e.kind,
                    String::from_utf8_lossy(&e.message)
                ),
            },
            Ok(other) => TaskStopResult::Failure {
                error: format!("RpcTaskManager: unexpected reply: {other:?}"),
            },
            Err(e) => TaskStopResult::Failure {
                error: format!("RpcTaskManager: transport error: {e}"),
            },
        }
    }

    fn description(&self) -> &str {
        "rpc (over daemon control socket)"
    }

    fn launch_commands(&self, params: &TaskLaunchParams) -> Vec<TaskLaunchCommand> {
        let params_json = match serde_json::to_vec(params) {
            Ok(v) => v,
            Err(err) => {
                warn!(
                    ?err,
                    "RpcTaskManager: encode TaskLaunchParams for launch_commands"
                );
                return Vec::new();
            }
        };
        let id = self.alloc_request_id();
        let req = ControlRequest::LaunchCommands(LaunchCommandsRequest {
            request_id: id,
            params_json,
        });
        let resp = match tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(self.send_and_await(req))
        }) {
            Ok(resp) => resp,
            Err(err) => {
                warn!(?err, "RpcTaskManager: launch_commands transport error");
                return Vec::new();
            }
        };
        match resp {
            ControlResponse::LaunchCommands(r) => serde_json::from_slice::<Vec<TaskLaunchCommand>>(
                &r.commands_json,
            )
            .unwrap_or_else(|err| {
                warn!(
                    ?err,
                    "RpcTaskManager: decode launch commands response failed"
                );
                Vec::new()
            }),
            ControlResponse::Error(e) => {
                warn!(
                    kind = e.kind,
                    message = %String::from_utf8_lossy(&e.message),
                    "RpcTaskManager: launch_commands server error"
                );
                Vec::new()
            }
            other => {
                warn!(
                    ?other,
                    "RpcTaskManager: unexpected reply to launch_commands"
                );
                Vec::new()
            }
        }
    }

    async fn register_external_session(
        &self,
        session_id: String,
        agent_pid: u32,
        mux_kind: String,
        window_ref: String,
        pane_ref: String,
        agent_choice: AgentChoice,
    ) -> Result<(), String> {
        let id = self.alloc_request_id();
        let agent_choice_json =
            serde_json::to_vec(&agent_choice).map_err(|e| format!("encode AgentChoice: {e}"))?;
        let resp = self
            .send_and_await(ControlRequest::RegisterExternalSession(
                RegisterExternalSessionRequest {
                    request_id: id,
                    session_id: session_id.into_bytes(),
                    agent_pid,
                    mux_kind: mux_kind.into_bytes(),
                    window_ref: window_ref.into_bytes(),
                    pane_ref: pane_ref.into_bytes(),
                    agent_choice_json,
                },
            ))
            .await
            .map_err(|e| format!("RpcTaskManager: transport error: {e}"))?;
        match resp {
            ControlResponse::RegisterExternalSession(r) => {
                if r.error.is_empty() {
                    Ok(())
                } else {
                    Err(String::from_utf8_lossy(&r.error).to_string())
                }
            }
            ControlResponse::Error(e) => Err(format!(
                "RpcTaskManager: server error (kind={}): {}",
                e.kind,
                String::from_utf8_lossy(&e.message)
            )),
            other => Err(format!("RpcTaskManager: unexpected reply: {other:?}")),
        }
    }

    async fn prepare_session(&self, params: TaskLaunchParams) -> Result<PreparedSession, String> {
        let id = self.alloc_request_id();
        let params_json =
            serde_json::to_vec(&params).map_err(|e| format!("encode TaskLaunchParams: {e}"))?;
        let resp = self
            .send_and_await(ControlRequest::PrepareSession(PrepareSessionRequest {
                request_id: id,
                params_json,
            }))
            .await
            .map_err(|e| format!("RpcTaskManager: transport error: {e}"))?;
        match resp {
            ControlResponse::PrepareSession(r) => {
                serde_json::from_slice::<Result<PreparedSession, String>>(&r.result_json)
                    .map_err(|e| format!("RpcTaskManager: decode PreparedSession result: {e}"))?
            }
            ControlResponse::Error(e) => Err(format!(
                "RpcTaskManager: server error (kind={}): {}",
                e.kind,
                String::from_utf8_lossy(&e.message)
            )),
            other => Err(format!("RpcTaskManager: unexpected reply: {other:?}")),
        }
    }

    async fn cleanup_arena_workspace(&self, session_id: &str) -> Result<(), String> {
        let id = self.alloc_request_id();
        let resp = self
            .send_and_await(ControlRequest::CleanupArenaWorkspace(
                CleanupArenaWorkspaceRequest {
                    request_id: id,
                    session_id: session_id.as_bytes().to_vec(),
                },
            ))
            .await
            .map_err(|e| format!("RpcTaskManager: transport error: {e}"))?;
        match resp {
            ControlResponse::CleanupArenaWorkspace(r) => {
                serde_json::from_slice::<Result<(), String>>(&r.result_json).map_err(|e| {
                    format!("RpcTaskManager: decode cleanup_arena_workspace result: {e}")
                })?
            }
            ControlResponse::Error(e) => Err(format!(
                "RpcTaskManager: server error (kind={}): {}",
                e.kind,
                String::from_utf8_lossy(&e.message)
            )),
            other => Err(format!("RpcTaskManager: unexpected reply: {other:?}")),
        }
    }

    /// M13d (N4a): drive the daemon's `PrepareWorkspace` RPC. Overrides
    /// the trait default so the daemon — not the caller — owns the
    /// subprocess invocation, giving every TaskManager consumer a
    /// consistent view of the prepared workspace.
    async fn prepare_workspace(
        &self,
        repo_path: std::path::PathBuf,
        starting_point: StartingPoint,
        working_copy_mode: WorkingCopyMode,
        fs_snapshots: Option<String>,
        task_id: Option<String>,
    ) -> Result<PreparedWorkspace, String> {
        let payload = PrepareWorkspaceRequestPayload {
            repo_path,
            starting_point,
            working_copy_mode,
            fs_snapshots,
            task_id,
        };
        let payload_json = serde_json::to_vec(&payload)
            .map_err(|e| format!("encode PrepareWorkspaceRequestPayload: {e}"))?;

        let id = self.alloc_request_id();
        let resp = self
            .send_and_await(ControlRequest::PrepareWorkspace(PrepareWorkspaceRequest {
                request_id: id,
                payload_json,
            }))
            .await
            .map_err(|e| format!("RpcTaskManager: transport error: {e}"))?;
        match resp {
            ControlResponse::PrepareWorkspace(r) => {
                serde_json::from_slice::<Result<PreparedWorkspace, String>>(&r.result_json)
                    .map_err(|e| format!("RpcTaskManager: decode PreparedWorkspace result: {e}"))?
            }
            ControlResponse::Error(e) => Err(format!(
                "RpcTaskManager: server error (kind={}): {}",
                e.kind,
                String::from_utf8_lossy(&e.message)
            )),
            other => Err(format!("RpcTaskManager: unexpected reply: {other:?}")),
        }
    }

    /// M13d (N4d): drive the daemon's `CleanupWorkspace` RPC.
    async fn cleanup_workspace(
        &self,
        cleanup_token: &str,
        exec_path: &std::path::Path,
    ) -> Result<(), String> {
        let id = self.alloc_request_id();
        let resp = self
            .send_and_await(ControlRequest::CleanupWorkspace(CleanupWorkspaceRequest {
                request_id: id,
                cleanup_token: cleanup_token.as_bytes().to_vec(),
                exec_path: exec_path.to_string_lossy().as_bytes().to_vec(),
            }))
            .await
            .map_err(|e| format!("RpcTaskManager: transport error: {e}"))?;
        match resp {
            ControlResponse::CleanupWorkspace(r) => {
                serde_json::from_slice::<Result<(), String>>(&r.result_json)
                    .map_err(|e| format!("RpcTaskManager: decode CleanupWorkspace result: {e}"))?
            }
            ControlResponse::Error(e) => Err(format!(
                "RpcTaskManager: server error (kind={}): {}",
                e.kind,
                String::from_utf8_lossy(&e.message)
            )),
            other => Err(format!("RpcTaskManager: unexpected reply: {other:?}")),
        }
    }
}

/// M13e2 (N6a): open a fresh control-plane IPC connection to the daemon,
/// issue a single [`OpenSessionSocketTunnelRequest`], and on success return
/// the underlying stream in raw byte mode (no further `ControlRequest`
/// framing).
///
/// The returned stream implements `AsyncRead + AsyncWrite + Unpin + Send +
/// 'static`, so it can be passed straight to M13e1's
/// `ah_cli::show_execution::run_follower` — the protocol code never knows it's
/// tunneled.
///
/// Use a *fresh* control-plane connection per call: the tunnel hijacks the
/// stream after the response, so this connection cannot be reused for further
/// RPCs. The shared [`RpcTaskManager`] connection is unaffected.
pub async fn open_session_socket_tunnel_via_daemon(
    control_sock_path: &std::path::Path,
    session_id: &str,
    execution_id: &str,
) -> std::result::Result<BoxedIpcStream, String> {
    let mut stream = ah_ipc::connect_trusted(control_sock_path).await.map_err(|e| {
        format!(
            "connect daemon control socket {}: {e}",
            control_sock_path.display()
        )
    })?;
    let request_id: u64 = 1;
    let req = ControlRequest::OpenSessionSocketTunnel(OpenSessionSocketTunnelRequest {
        request_id,
        session_id: session_id.as_bytes().to_vec(),
        execution_id: execution_id.as_bytes().to_vec(),
    });
    req.write_to(&mut stream)
        .await
        .map_err(|e| format!("write OpenSessionSocketTunnel: {e}"))?;
    let resp = ControlResponse::read_from(&mut stream)
        .await
        .map_err(|e| format!("read OpenSessionSocketTunnel response: {e}"))?;
    match resp {
        ControlResponse::OpenSessionSocketTunnel(r) if r.ok && r.request_id == request_id => {
            Ok(stream)
        }
        ControlResponse::OpenSessionSocketTunnel(r) => Err(format!(
            "daemon refused tunnel: {}",
            String::from_utf8_lossy(&r.error)
        )),
        ControlResponse::Error(e) => Err(format!(
            "daemon error (kind={}): {}",
            e.kind,
            String::from_utf8_lossy(&e.message)
        )),
        other => Err(format!(
            "unexpected reply to OpenSessionSocketTunnel: {other:?}"
        )),
    }
}

/// Fleet Connect M2: ask a running daemon to reconcile the fleet **now**.
///
/// `ah login` and `ah logout` call this after writing the platform session
/// store so the membership change takes effect immediately rather than at the
/// next daemon start (`Auto-Daemonization.md` §_Automatic fleet enrollment_
/// step 2).
///
/// Takes a connected stream rather than a socket path because `ah login` has
/// already had to go through `ensure_daemon_running` (which spawns the daemon
/// when none is up and hands back a live control connection); reconnecting by
/// path afterwards would race a daemon that is still finishing its bind.
///
/// On success returns the daemon's JSON summary of what it did.
pub async fn reconcile_fleet_on_stream(
    stream: &mut BoxedIpcStream,
) -> std::result::Result<String, String> {
    let request_id: u64 = 1;
    let req = ControlRequest::ReconcileFleet(ReconcileFleetRequest { request_id });
    req.write_to(stream).await.map_err(|e| format!("write ReconcileFleet: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read ReconcileFleet response: {e}"))?;
    match resp {
        ControlResponse::ReconcileFleet(r) if r.request_id == request_id => {
            match serde_json::from_slice::<std::result::Result<String, String>>(&r.result_json) {
                Ok(inner) => inner,
                Err(e) => Err(format!("decode ReconcileFleet result: {e}")),
            }
        }
        ControlResponse::Error(e) => Err(format!(
            "daemon error (kind={}): {}",
            e.kind,
            String::from_utf8_lossy(&e.message)
        )),
        other => Err(format!("unexpected reply to ReconcileFleet: {other:?}")),
    }
}

/// Login-First-Onboarding M6: ask a running daemon, on an already-connected
/// control stream, for its own fleet enrollments (`ah login status`).
///
/// `Ok` is the daemon's JSON array of enrollment rows, undecoded: the row type
/// lives in `ah-cli`. A daemon with no fleet pool answers `Err` with the
/// reason; one that predates the request closes the connection on it, which
/// also comes back as `Err`.
pub async fn fleet_enrollments_on_stream(
    stream: &mut BoxedIpcStream,
) -> std::result::Result<serde_json::Value, String> {
    let request_id: u64 = 1;
    let req = ControlRequest::GetFleetEnrollments(GetFleetEnrollmentsRequest { request_id });
    req.write_to(stream)
        .await
        .map_err(|e| format!("write GetFleetEnrollments: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read GetFleetEnrollments response: {e}"))?;
    match resp {
        ControlResponse::GetFleetEnrollments(r) if r.request_id == request_id => {
            serde_json::from_slice::<std::result::Result<serde_json::Value, String>>(&r.result_json)
                .unwrap_or_else(|e| Err(format!("decode GetFleetEnrollments result: {e}")))
        }
        ControlResponse::Error(e) => Err(format!(
            "daemon error (kind={}): {}",
            e.kind,
            String::from_utf8_lossy(&e.message)
        )),
        other => Err(format!(
            "unexpected reply to GetFleetEnrollments: {other:?}"
        )),
    }
}

/// Daemon-as-single-writer: send `payload_json` (an
/// `ah_notification_routing::QueueWriteRequest`) to the daemon on an
/// already-connected control stream and return its JSON reply.
///
/// `Err` is a daemon that could not perform the write at all: none wired in, a
/// sandboxed caller (refused by the steering gate), or one that predates the
/// request, which closes the connection on it. The caller treats every `Err`
/// as "the daemon is unavailable" and writes directly; it does not time the
/// exchange out itself, so it must wrap this in its own deadline.
pub async fn queue_write_on_stream(
    stream: &mut BoxedIpcStream,
    payload_json: Vec<u8>,
) -> std::result::Result<serde_json::Value, String> {
    let request_id: u64 = 1;
    let req = ControlRequest::QueueWrite(QueueWriteWireRequest {
        request_id,
        payload_json,
    });
    req.write_to(stream).await.map_err(|e| format!("write QueueWrite: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read QueueWrite response: {e}"))?;
    match resp {
        ControlResponse::QueueWrite(r) if r.request_id == request_id => {
            serde_json::from_slice::<std::result::Result<serde_json::Value, String>>(&r.result_json)
                .unwrap_or_else(|e| Err(format!("decode QueueWrite result: {e}")))
        }
        ControlResponse::Error(e) => Err(format!(
            "daemon error (kind={}): {}",
            e.kind,
            String::from_utf8_lossy(&e.message)
        )),
        other => Err(format!("unexpected reply to QueueWrite: {other:?}")),
    }
}

/// RA-M1b S2: send `payload_json` (an `ah-cli` `SessionWriteRequest`) to the
/// daemon on an already-connected control stream and return its JSON reply.
///
/// `Err` is a daemon that could not perform the write at all: none wired in, a
/// sandboxed caller (refused by the steering gate), or one that predates the
/// request, which closes the connection. The caller treats every `Err` as "the
/// daemon is unavailable" and writes the registry itself; it does not time the
/// exchange out itself, so it must wrap this in its own deadline.
pub async fn session_write_on_stream(
    stream: &mut BoxedIpcStream,
    payload_json: Vec<u8>,
) -> std::result::Result<serde_json::Value, String> {
    use ah_core::control_plane_wire::SessionWriteWireRequest;
    let request_id: u64 = 1;
    let req = ControlRequest::SessionWrite(SessionWriteWireRequest {
        request_id,
        payload_json,
    });
    req.write_to(stream).await.map_err(|e| format!("write SessionWrite: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read SessionWrite response: {e}"))?;
    match resp {
        ControlResponse::SessionWrite(r) if r.request_id == request_id => {
            serde_json::from_slice::<std::result::Result<serde_json::Value, String>>(&r.result_json)
                .unwrap_or_else(|e| Err(format!("decode SessionWrite result: {e}")))
        }
        ControlResponse::Error(e) => Err(format!(
            "daemon error (kind={}): {}",
            e.kind,
            String::from_utf8_lossy(&e.message)
        )),
        other => Err(format!("unexpected reply to SessionWrite: {other:?}")),
    }
}

/// What looking for the running local daemon found
/// ([`connect_running_daemon`]).
pub enum RunningDaemon {
    /// No daemon runs: its PID file is missing or unreadable, or names a
    /// process that is gone.
    NotRunning,
    /// The PID file names a live daemon, but its control socket did not take
    /// the connection; the reason in words.
    Unreachable(String),
    /// A control stream to the running daemon.
    Connected(BoxedIpcStream),
}

/// Connect to the control socket of the daemon the PID file at `pid_file`
/// describes (`ah_server::paths::resolve_active_pid_file_path` for this
/// process's daemon). Never starts a daemon: a reader of the daemon's state
/// must not bring up the thing it reports on. The caller bounds the time the
/// connection and what it asks take.
pub async fn connect_running_daemon(pid_file: &std::path::Path) -> RunningDaemon {
    let control_sock = match crate::pidfile::read_pid_file_opt(pid_file) {
        Ok(Some(pid)) if crate::pidfile::is_pid_alive(pid.pid) => pid.control_sock,
        _ => return RunningDaemon::NotRunning,
    };
    match ah_ipc::connect(&control_sock).await {
        Ok(stream) => RunningDaemon::Connected(stream),
        Err(error) => RunningDaemon::Unreachable(error.to_string()),
    }
}

/// Federated-Remote-Daemon M1: ask a running daemon, on an already-connected
/// control stream, for the state of its persistent upstream connections (one
/// row per enabled `[servers.<name>]` entry). A daemon without a connection
/// pool, or one that predates the request, answers `Err` with the reason.
pub async fn server_connections_on_stream(
    stream: &mut BoxedIpcStream,
) -> std::result::Result<Vec<crate::server_pool::ServerConnectionStatus>, String> {
    let request_id: u64 = 1;
    let req = ControlRequest::GetServerConnections(GetServerConnectionsRequest { request_id });
    req.write_to(stream)
        .await
        .map_err(|e| format!("write GetServerConnections: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read GetServerConnections response: {e}"))?;
    match resp {
        ControlResponse::GetServerConnections(r) if r.request_id == request_id => {
            serde_json::from_slice::<
                std::result::Result<Vec<crate::server_pool::ServerConnectionStatus>, String>,
            >(&r.result_json)
            .unwrap_or_else(|e| Err(format!("decode GetServerConnections result: {e}")))
        }
        ControlResponse::Error(e) => Err(format!(
            "daemon error (kind={}): {}",
            e.kind,
            String::from_utf8_lossy(&e.message)
        )),
        other => Err(format!(
            "unexpected reply to GetServerConnections: {other:?}"
        )),
    }
}

/// Decode a `GetFleetTargets` reply.
fn decode_fleet_targets(
    result_json: &[u8],
) -> std::result::Result<Vec<crate::fleet_tasks::FleetTargetServer>, String> {
    serde_json::from_slice::<
        std::result::Result<Vec<crate::fleet_tasks::FleetTargetServer>, String>,
    >(result_json)
    .unwrap_or_else(|e| Err(format!("decode GetFleetTargets result: {e}")))
}

/// The Fleet choices `targets` offer ([`ah_core::fleet_target::fleet_choices`]).
pub fn fleet_choices_of(targets: &[crate::fleet_tasks::FleetTargetServer]) -> Vec<String> {
    ah_core::fleet_target::fleet_choices(
        targets
            .iter()
            .map(|target| (target.server.name.as_str(), target.executors.as_slice())),
    )
}

/// Self-Hosted-Fleet M14: ask a running daemon for its connected servers and
/// their executors, on an already-connected control stream.
pub async fn fleet_targets_on_stream(
    stream: &mut BoxedIpcStream,
) -> std::result::Result<Vec<crate::fleet_tasks::FleetTargetServer>, String> {
    let request_id: u64 = 1;
    let req = ControlRequest::GetFleetTargets(GetFleetTargetsRequest { request_id });
    req.write_to(stream).await.map_err(|e| format!("write GetFleetTargets: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read GetFleetTargets response: {e}"))?;
    match resp {
        ControlResponse::GetFleetTargets(r) if r.request_id == request_id => {
            decode_fleet_targets(&r.result_json)
        }
        ControlResponse::Error(e) => Err(format!(
            "daemon error (kind={}): {}",
            e.kind,
            String::from_utf8_lossy(&e.message)
        )),
        other => Err(format!("unexpected reply to GetFleetTargets: {other:?}")),
    }
}

/// Federated-Remote-Daemon M3: carry `request` through a running daemon's
/// session routing table, on an already-connected control stream.
///
/// `Ok` is what the routing table did: [`SessionRouteReply::Local`] tells the
/// caller to use its local path; the other replies are the session's server
/// answering, failing, being offline, or nobody knowing the session. `Err`
/// means the daemon could not route at all — it has no connection pool, it
/// predates these requests (it closes the connection on a request it cannot
/// decode), or the stream failed — and the caller should behave as if no
/// daemon brokered sessions.
pub async fn route_session_on_stream(
    stream: &mut BoxedIpcStream,
    request: &crate::session_router::SessionRequest,
) -> std::result::Result<crate::session_router::SessionRouteReply, String> {
    use crate::session_router::SessionOperation;
    use ah_core::control_plane_wire::{
        GetSessionDiffRequest, GetSessionRequest, GetSessionTimelineRequest,
        SendSessionPromptRequest, StopSessionRequest,
    };
    let request_id: u64 = 1;
    let session_id = request.session_id.as_bytes().to_vec();
    let server = request.server.clone().unwrap_or_default().into_bytes();
    let (req, what) = match &request.operation {
        SessionOperation::Get => (
            ControlRequest::GetSession(GetSessionRequest {
                request_id,
                session_id,
                server,
            }),
            "GetSession",
        ),
        SessionOperation::Stop { reason } => (
            ControlRequest::StopSession(StopSessionRequest {
                request_id,
                session_id,
                server,
                reason: reason.clone().unwrap_or_default().into_bytes(),
            }),
            "StopSession",
        ),
        SessionOperation::Prompt(prompt) => (
            ControlRequest::SendSessionPrompt(SendSessionPromptRequest {
                request_id,
                session_id,
                server,
                prompt_json: serde_json::to_vec(prompt)
                    .map_err(|e| format!("encode the SessionPromptRequest: {e}"))?,
            }),
            "SendSessionPrompt",
        ),
        SessionOperation::Diff { path, query } => (
            ControlRequest::GetSessionDiff(GetSessionDiffRequest {
                request_id,
                session_id,
                server,
                path: path.clone().unwrap_or_default().into_bytes(),
                query_json: serde_json::to_vec(query)
                    .map_err(|e| format!("encode the SessionFileDiffQuery: {e}"))?,
            }),
            "GetSessionDiff",
        ),
        SessionOperation::Timeline => (
            ControlRequest::GetSessionTimeline(GetSessionTimelineRequest {
                request_id,
                session_id,
                server,
            }),
            "GetSessionTimeline",
        ),
    };
    req.write_to(stream).await.map_err(|e| format!("write {what}: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read the {what} response: {e}"))?;
    let reply = match resp {
        ControlResponse::GetSession(r)
        | ControlResponse::StopSession(r)
        | ControlResponse::SendSessionPrompt(r)
        | ControlResponse::GetSessionDiff(r)
        | ControlResponse::GetSessionTimeline(r)
            if r.request_id == request_id =>
        {
            r
        }
        ControlResponse::Error(e) => {
            return Err(format!(
                "daemon error (kind={}): {}",
                e.kind,
                String::from_utf8_lossy(&e.message)
            ));
        }
        other => return Err(format!("unexpected reply to {what}: {other:?}")),
    };
    serde_json::from_slice::<std::result::Result<crate::session_router::SessionRouteReply, String>>(
        &reply.result_json,
    )
    .unwrap_or_else(|e| Err(format!("decode the {what} result: {e}")))
}

/// Self-Hosted-Fleet M13: ask a running daemon, on a fresh control stream it
/// will consume, to attach the terminal of `session_id` wherever it runs.
///
/// On a `remote` reply the stream is the attached terminal from then on (the
/// session-socket protocol, as a recorder's socket carries it) and is
/// returned with the reply; every other reply returns the stream unchanged
/// and still in request mode, beside the reply. `Err` means the daemon could
/// not answer (no connection pool, a daemon that predates the request and
/// closes the connection, a failed stream): behave as if no daemon brokered.
pub async fn attach_session_terminal_on_stream(
    mut stream: BoxedIpcStream,
    session_id: &str,
    server: Option<&str>,
    options: &crate::upstream::TerminalAttachOptions,
) -> std::result::Result<(crate::session_router::SessionRouteReply, BoxedIpcStream), String> {
    let request_id: u64 = 1;
    let req = ControlRequest::AttachSessionTerminal(
        ah_core::control_plane_wire::AttachSessionTerminalRequest {
            request_id,
            session_id: session_id.as_bytes().to_vec(),
            server: server.unwrap_or_default().as_bytes().to_vec(),
            options_json: serde_json::to_vec(options)
                .map_err(|e| format!("encode the attach options: {e}"))?,
        },
    );
    req.write_to(&mut stream)
        .await
        .map_err(|e| format!("write AttachSessionTerminal: {e}"))?;
    let resp = ControlResponse::read_from(&mut stream)
        .await
        .map_err(|e| format!("read the AttachSessionTerminal response: {e}"))?;
    let reply = match resp {
        ControlResponse::AttachSessionTerminal(r) if r.request_id == request_id => r,
        ControlResponse::Error(e) => {
            return Err(format!(
                "daemon error (kind={}): {}",
                e.kind,
                String::from_utf8_lossy(&e.message)
            ));
        }
        other => {
            return Err(format!(
                "unexpected reply to AttachSessionTerminal: {other:?}"
            ));
        }
    };
    let reply = serde_json::from_slice::<
        std::result::Result<crate::session_router::SessionRouteReply, String>,
    >(&reply.result_json)
    .unwrap_or_else(|e| Err(format!("decode the AttachSessionTerminal result: {e}")))?;
    Ok((reply, stream))
}

/// Federated-Remote-Daemon M2: ask a running daemon, on an already-connected
/// control stream, for its index of remote sessions. A daemon without a
/// connection pool, or one that predates the request, answers `Err`.
pub async fn remote_sessions_on_stream(
    stream: &mut BoxedIpcStream,
) -> std::result::Result<crate::upstream::RemoteSessionsSnapshot, String> {
    let request_id: u64 = 1;
    let req =
        ControlRequest::GetRemoteSessions(ah_core::control_plane_wire::GetRemoteSessionsRequest {
            request_id,
        });
    req.write_to(stream)
        .await
        .map_err(|e| format!("write GetRemoteSessions: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read GetRemoteSessions response: {e}"))?;
    match resp {
        ControlResponse::GetRemoteSessions(r) if r.request_id == request_id => {
            serde_json::from_slice::<
                std::result::Result<crate::upstream::RemoteSessionsSnapshot, String>,
            >(&r.result_json)
            .unwrap_or_else(|e| Err(format!("decode GetRemoteSessions result: {e}")))
        }
        ControlResponse::Error(e) => Err(format!(
            "daemon error (kind={}): {}",
            e.kind,
            String::from_utf8_lossy(&e.message)
        )),
        other => Err(format!("unexpected reply to GetRemoteSessions: {other:?}")),
    }
}

/// Federated-Remote-Daemon M2: subscribe, on an already-connected control
/// stream, to a remote session's elevated streams (`server` empty: the
/// daemon resolves it from its index). Returns the subscription id and the
/// server; the frames then arrive on the stream ([`read_session_stream_frame`]).
/// The subscription lasts until [`unsubscribe_session_events_on_stream`] or
/// until the stream closes.
pub async fn subscribe_session_events_on_stream(
    stream: &mut BoxedIpcStream,
    request_id: u64,
    session_id: &str,
    server: &str,
) -> std::result::Result<(u64, String), String> {
    let req = ControlRequest::SubscribeSessionEvents(
        ah_core::control_plane_wire::SubscribeSessionEventsRequest {
            request_id,
            session_id: session_id.as_bytes().to_vec(),
            server: server.as_bytes().to_vec(),
        },
    );
    req.write_to(stream)
        .await
        .map_err(|e| format!("write SubscribeSessionEvents: {e}"))?;
    loop {
        let resp = ControlResponse::read_from(stream)
            .await
            .map_err(|e| format!("read SubscribeSessionEvents response: {e}"))?;
        match resp {
            ControlResponse::SubscribeSessionEvents(r) if r.request_id == request_id => {
                return if r.ok {
                    Ok((
                        r.subscription_id,
                        String::from_utf8_lossy(&r.server).to_string(),
                    ))
                } else {
                    Err(String::from_utf8_lossy(&r.error).to_string())
                };
            }
            // Frames of an earlier subscription on this stream.
            ControlResponse::SessionStreamFrame(_) => continue,
            ControlResponse::Error(e) => {
                return Err(format!(
                    "daemon error (kind={}): {}",
                    e.kind,
                    String::from_utf8_lossy(&e.message)
                ));
            }
            other => {
                return Err(format!(
                    "unexpected reply to SubscribeSessionEvents: {other:?}"
                ));
            }
        }
    }
}

/// Read the next elevated-session frame pushed on `stream`, with the id of
/// the subscription it belongs to. Replies to other requests are skipped.
pub async fn read_session_stream_frame(
    stream: &mut BoxedIpcStream,
) -> std::result::Result<(u64, crate::adaptive_stream::ElevatedFrame), String> {
    loop {
        let resp = ControlResponse::read_from(stream)
            .await
            .map_err(|e| format!("read a session stream frame: {e}"))?;
        if let ControlResponse::SessionStreamFrame(push) = resp {
            let frame = serde_json::from_slice(&push.frame_json)
                .map_err(|e| format!("decode a session stream frame: {e}"))?;
            return Ok((push.subscription_id, frame));
        }
    }
}

/// End an elevated subscription opened on `stream`. Frames still in flight
/// are skipped while waiting for the reply.
pub async fn unsubscribe_session_events_on_stream(
    stream: &mut BoxedIpcStream,
    request_id: u64,
    subscription_id: u64,
) -> std::result::Result<bool, String> {
    let req = ControlRequest::UnsubscribeSessionEvents(
        ah_core::control_plane_wire::UnsubscribeSessionEventsRequest {
            request_id,
            subscription_id,
        },
    );
    req.write_to(stream)
        .await
        .map_err(|e| format!("write UnsubscribeSessionEvents: {e}"))?;
    loop {
        let resp = ControlResponse::read_from(stream)
            .await
            .map_err(|e| format!("read UnsubscribeSessionEvents response: {e}"))?;
        match resp {
            ControlResponse::UnsubscribeSessionEvents(r) if r.request_id == request_id => {
                return Ok(r.ok);
            }
            ControlResponse::SessionStreamFrame(_) => continue,
            ControlResponse::Error(e)
                if e.kind == ah_core::control_plane_wire::ERROR_KIND_LAGGED =>
            {
                continue;
            }
            other => {
                return Err(format!(
                    "unexpected reply to UnsubscribeSessionEvents: {other:?}"
                ));
            }
        }
    }
}

/// GA7 / DMI-AREQ1: send one desktop request on an already-connected control
/// stream and return the daemon's answer as it arrived. `ok` and the refusal
/// fields are the caller's to read; a transport failure or an unexpected
/// reply is `Err`.
///
/// `capability` is empty for the user's own client. A sandboxed caller
/// presents the token it was given for `session_id`.
pub async fn desktop_on_stream(
    stream: &mut BoxedIpcStream,
    request_id: u64,
    session_id: &str,
    capability: &str,
    op: &ah_core::desktop_input::DesktopOp,
) -> std::result::Result<ah_core::control_plane_wire::DesktopResponse, String> {
    use ah_core::control_plane_wire::DesktopRequest;
    let req = ControlRequest::Desktop(DesktopRequest {
        request_id,
        session_id: session_id.as_bytes().to_vec(),
        capability: capability.as_bytes().to_vec(),
        op_json: op.to_json(),
    });
    req.write_to(stream).await.map_err(|e| format!("write Desktop: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read Desktop response: {e}"))?;
    match resp {
        ControlResponse::Desktop(r) if r.request_id == request_id => Ok(r),
        ControlResponse::Error(e) => Err(format!(
            "daemon error (kind={}): {}",
            e.kind,
            String::from_utf8_lossy(&e.message)
        )),
        other => Err(format!("unexpected reply to Desktop: {other:?}")),
    }
}

/// M11 (AUL-AREQ2): one operation on the daemon's primary-dashboard
/// registry. A dashboard sends `Register`, then `Renew` (and `Claim`) on the
/// **same** stream, and keeps it open for as long as it runs: the daemon binds
/// the registration to this connection and removes it when the connection
/// closes. The reply's `ok`, `code` and `result_json` are the caller's to read.
pub async fn dashboard_on_stream(
    stream: &mut BoxedIpcStream,
    request_id: u64,
    op: &ah_core::dashboard_wire::DashboardOp,
) -> std::result::Result<ah_core::control_plane_wire::DashboardResponse, String> {
    use ah_core::control_plane_wire::DashboardRequest;
    let req = ControlRequest::Dashboard(DashboardRequest {
        request_id,
        op_json: op.to_json(),
    });
    req.write_to(stream).await.map_err(|e| format!("write Dashboard: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read Dashboard response: {e}"))?;
    match resp {
        ControlResponse::Dashboard(r) if r.request_id == request_id => Ok(r),
        ControlResponse::Error(e) => Err(format!(
            "daemon error (kind={}): {}",
            e.kind,
            String::from_utf8_lossy(&e.message)
        )),
        other => Err(format!("unexpected reply to Dashboard: {other:?}")),
    }
}

/// GA7 / DMI-AREQ1: the grant status query, for the user's own client.
pub async fn desktop_grants_on_stream(
    stream: &mut BoxedIpcStream,
) -> std::result::Result<ah_core::control_plane_wire::DesktopGrantsResponse, String> {
    use ah_core::control_plane_wire::DesktopGrantsRequest;
    let request_id: u64 = 1;
    let req = ControlRequest::DesktopGrants(DesktopGrantsRequest { request_id });
    req.write_to(stream).await.map_err(|e| format!("write DesktopGrants: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read DesktopGrants response: {e}"))?;
    match resp {
        ControlResponse::DesktopGrants(r) if r.request_id == request_id => Ok(r),
        other => Err(format!("unexpected reply to DesktopGrants: {other:?}")),
    }
}

/// GA8 / DMI-AREQ1: ask the daemon to raise the OS prompt for `grant` (its
/// name, `Grant::as_str`), from the user's own client.
pub async fn desktop_request_grant_on_stream(
    stream: &mut BoxedIpcStream,
    request_id: u64,
    grant: &str,
) -> std::result::Result<ah_core::control_plane_wire::DesktopRequestGrantResponse, String> {
    use ah_core::control_plane_wire::DesktopRequestGrantRequest;
    let req = ControlRequest::DesktopRequestGrant(DesktopRequestGrantRequest {
        request_id,
        grant: grant.as_bytes().to_vec(),
    });
    req.write_to(stream)
        .await
        .map_err(|e| format!("write DesktopRequestGrant: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read DesktopRequestGrant response: {e}"))?;
    match resp {
        ControlResponse::DesktopRequestGrant(r) if r.request_id == request_id => Ok(r),
        ControlResponse::Error(e) => Err(format!(
            "daemon error (kind={}): {}",
            e.kind,
            String::from_utf8_lossy(&e.message)
        )),
        other => Err(format!(
            "unexpected reply to DesktopRequestGrant: {other:?}"
        )),
    }
}

/// GA7 / DMI-AREQ1: mint a desktop capability for a sandboxed caller, from the
/// user's own client. Returns the token; the daemon refuses any other caller.
///
/// # Errors
///
/// The daemon's refusal, or a transport failure.
pub async fn mint_desktop_capability_on_stream(
    stream: &mut BoxedIpcStream,
    session_id: &str,
    agent: &str,
    verbs: &[&str],
    apps: &[String],
    ttl_secs: u64,
) -> std::result::Result<String, String> {
    use ah_core::control_plane_wire::MintDesktopCapabilityRequest;
    let request_id: u64 = 1;
    let req = ControlRequest::MintDesktopCapability(MintDesktopCapabilityRequest {
        request_id,
        session_id: session_id.as_bytes().to_vec(),
        agent: agent.as_bytes().to_vec(),
        verbs: verbs.iter().map(|verb| verb.as_bytes().to_vec()).collect(),
        apps: apps.iter().map(|app| app.as_bytes().to_vec()).collect(),
        ttl_secs,
    });
    req.write_to(stream)
        .await
        .map_err(|e| format!("write MintDesktopCapability: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read MintDesktopCapability response: {e}"))?;
    match resp {
        ControlResponse::MintDesktopCapability(r) if r.request_id == request_id => {
            if !r.ok {
                return Err(String::from_utf8_lossy(&r.error).into_owned());
            }
            String::from_utf8(r.token)
                .map_err(|_| "the daemon returned a capability that is not UTF-8".to_string())
        }
        other => Err(format!(
            "unexpected reply to MintDesktopCapability: {other:?}"
        )),
    }
}

/// The limit-ingest capability of a session's capture wrapper (Account
/// Limits Dashboard AL2c), as [`request_session_capability_on_stream`]
/// returns it. `Debug` never renders the token.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionIngestCapability {
    /// The session capability token (grants no data source). Never logged.
    pub token: String,
    /// The daemon's session listener (`http://127.0.0.1:<port>/api/v1`).
    pub session_url: String,
}

impl std::fmt::Debug for SessionIngestCapability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionIngestCapability")
            .field("token", &"<redacted>")
            .field("session_url", &self.session_url)
            .finish()
    }
}

/// Why a capability was not minted ([`request_session_capability_typed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MintFailure {
    /// The daemon was not reached or did not answer as one that speaks the
    /// request (the connection broke, an older daemon closed on it, a reply of
    /// the wrong shape): the caller may do without it, as it would with no daemon.
    Unavailable(String),
    /// The daemon answered and refused (its own error, or `ok: false`): the caller
    /// must not read that as "no daemon" and write the file itself.
    Refused(String),
}

impl std::fmt::Display for MintFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(message) | Self::Refused(message) => f.write_str(message),
        }
    }
}

/// Account Limits Dashboard AL2c: ask a running daemon, on an
/// already-connected control stream, for the limit-ingest capability of
/// `session_id`'s capture wrapper, naming the accounts (`<agent>:<name>`)
/// whose limit observations it may post. The daemon answers only a peer it
/// attests as unsandboxed; a refusal (or a daemon that predates the request,
/// which answers it as undecodable) comes back as `Err` with the reason.
///
/// With `bind_to_connection` the token lives only while `stream` stays open:
/// the caller keeps the stream for as long as the wrapper records, and the
/// daemon revokes the token when it closes. Without it the token expires a
/// day after minting (for a launcher that `exec`s into its sandbox).
///
/// The failure says whether the daemon answered and refused ([`MintFailure::Refused`])
/// or was not reached ([`MintFailure::Unavailable`]).
pub async fn request_session_capability_typed(
    stream: &mut BoxedIpcStream,
    session_id: &str,
    limit_accounts: &[String],
    bind_to_connection: bool,
) -> std::result::Result<SessionIngestCapability, MintFailure> {
    use ah_core::control_plane_wire::MintSessionCapabilityRequest;
    let request_id: u64 = 1;
    let req = ControlRequest::MintSessionCapability(MintSessionCapabilityRequest {
        request_id,
        session_id: session_id.as_bytes().to_vec(),
        limit_accounts: limit_accounts.iter().map(|account| account.as_bytes().to_vec()).collect(),
        bind_to_connection,
    });
    req.write_to(stream)
        .await
        .map_err(|e| MintFailure::Unavailable(format!("write MintSessionCapability: {e}")))?;
    let resp = ControlResponse::read_from(stream).await.map_err(|e| {
        MintFailure::Unavailable(format!("read MintSessionCapability response: {e}"))
    })?;
    match resp {
        ControlResponse::MintSessionCapability(r) if r.request_id == request_id => {
            if !r.ok {
                return Err(MintFailure::Refused(
                    String::from_utf8_lossy(&r.error).into_owned(),
                ));
            }
            let token = String::from_utf8(r.token).map_err(|_| {
                MintFailure::Unavailable(
                    "the daemon returned a token that is not UTF-8".to_string(),
                )
            })?;
            let session_url = String::from_utf8(r.session_url).map_err(|_| {
                MintFailure::Unavailable(
                    "the daemon returned a session URL that is not UTF-8".to_string(),
                )
            })?;
            Ok(SessionIngestCapability { token, session_url })
        }
        ControlResponse::Error(e) => Err(MintFailure::Refused(format!(
            "daemon error (kind={}): {}",
            e.kind,
            String::from_utf8_lossy(&e.message)
        ))),
        other => Err(MintFailure::Unavailable(format!(
            "unexpected reply to MintSessionCapability: {other:?}"
        ))),
    }
}

/// Account Limits Dashboard AL2c: ask a running daemon, on an
/// already-connected control stream, for the limit-ingest capability of
/// `session_id`'s capture wrapper, naming the accounts (`<agent>:<name>`)
/// whose limit observations it may post. The daemon answers only a peer it
/// attests as unsandboxed; a refusal (or a daemon that predates the request,
/// which answers it as undecodable) comes back as `Err` with the reason.
///
/// With `bind_to_connection` the token lives only while `stream` stays open:
/// the caller keeps the stream for as long as the wrapper records, and the
/// daemon revokes the token when it closes. Without it the token expires a
/// day after minting (for a launcher that `exec`s into its sandbox).
pub async fn request_session_capability_on_stream(
    stream: &mut BoxedIpcStream,
    session_id: &str,
    limit_accounts: &[String],
    bind_to_connection: bool,
) -> std::result::Result<SessionIngestCapability, String> {
    request_session_capability_typed(stream, session_id, limit_accounts, bind_to_connection)
        .await
        .map_err(|failure| failure.to_string())
}

/// A direct launch's browser session, as [`request_browser_session_on_stream`]
/// returns it. `Debug` never renders the environment, which holds the token.
#[derive(Clone, PartialEq, Eq)]
pub struct BrowserSessionGrant {
    /// The session's id (the launch's own, or the one the daemon chose).
    pub session_id: String,
    /// The agent's environment entries (`AH_SESSION_TOKEN`,
    /// `AH_DAEMON_SESSION_URL`, `AH_DATA_SOURCE_GRANT`, `AH_SESSION_ID`).
    pub env: Vec<(String, String)>,
}

impl std::fmt::Debug for BrowserSessionGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserSessionGrant")
            .field("session_id", &self.session_id)
            .field(
                "env",
                &self.env.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// AQ6: ask a running daemon, on an already-connected control stream, to
/// start the browser session of a directly launched sandboxed agent that is
/// granted `browser_profiles` (`browser-profile:<name>` sources)
/// (`specs/Browser-Automation/Browser-Command.md` § "From inside a
/// sandbox"). `session_id` is the launch's own id, or empty for the daemon to
/// choose one. The session lives while `stream` stays open: the caller holds
/// the stream until its agent exits. The daemon answers only a peer it
/// attests as unsandboxed; a refusal (or a daemon that predates the request)
/// comes back as `Err`.
pub async fn request_browser_session_on_stream(
    stream: &mut BoxedIpcStream,
    session_id: &str,
    browser_profiles: &[String],
    allow_network: bool,
) -> std::result::Result<BrowserSessionGrant, String> {
    use ah_core::control_plane_wire::MintBrowserSessionRequest;
    let request_id: u64 = 1;
    let req = ControlRequest::MintBrowserSession(MintBrowserSessionRequest {
        request_id,
        session_id: session_id.as_bytes().to_vec(),
        browser_profiles: browser_profiles
            .iter()
            .map(|source| source.as_bytes().to_vec())
            .collect(),
        allow_network,
    });
    req.write_to(stream)
        .await
        .map_err(|e| format!("write MintBrowserSession: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read MintBrowserSession response: {e}"))?;
    match resp {
        ControlResponse::MintBrowserSession(r) if r.request_id == request_id => {
            if !r.ok {
                return Err(String::from_utf8_lossy(&r.error).into_owned());
            }
            let session_id = String::from_utf8(r.session_id)
                .map_err(|_| "the daemon returned a session id that is not UTF-8".to_string())?;
            let env: Vec<(String, String)> = serde_json::from_slice(&r.env_json)
                .map_err(|e| format!("the daemon's session environment: {e}"))?;
            Ok(BrowserSessionGrant { session_id, env })
        }
        ControlResponse::Error(e) => Err(format!(
            "daemon error (kind={}): {}",
            e.kind,
            String::from_utf8_lossy(&e.message)
        )),
        other => Err(format!("unexpected reply to MintBrowserSession: {other:?}")),
    }
}

/// SDS5: ask a running daemon for a UI credential on an already-connected
/// control stream (`ah webui --open`, `--login-url`, `--gui-token`).
///
/// `kind` is [`ah_core::control_plane_wire::UI_CREDENTIAL_LOGIN_CODE`] or
/// [`ah_core::control_plane_wire::UI_CREDENTIAL_GUI_TOKEN`]. The daemon
/// answers only a peer it attests as unsandboxed (and, on macOS, signed like
/// itself); a refusal comes back as `Err` with the daemon's reason. The
/// returned secret must never be logged.
pub async fn request_ui_credential_on_stream(
    stream: &mut BoxedIpcStream,
    kind: u8,
) -> std::result::Result<String, String> {
    use ah_core::control_plane_wire::MintUiCredentialRequest;
    let request_id: u64 = 1;
    let req = ControlRequest::MintUiCredential(MintUiCredentialRequest { request_id, kind });
    req.write_to(stream).await.map_err(|e| format!("write MintUiCredential: {e}"))?;
    let resp = ControlResponse::read_from(stream)
        .await
        .map_err(|e| format!("read MintUiCredential response: {e}"))?;
    match resp {
        ControlResponse::MintUiCredential(r) if r.request_id == request_id => {
            if r.ok {
                String::from_utf8(r.secret)
                    .map_err(|_| "the daemon returned a credential that is not UTF-8".to_string())
            } else {
                Err(String::from_utf8_lossy(&r.error).into_owned())
            }
        }
        ControlResponse::Error(e) => Err(format!(
            "daemon error (kind={}): {}",
            e.kind,
            String::from_utf8_lossy(&e.message)
        )),
        other => Err(format!("unexpected reply to MintUiCredential: {other:?}")),
    }
}
