// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client side of the TaskManager RPC over the control socket.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_core::control_plane_wire::{
    ClearTaskRequest, ControlRequest, ControlResponse, ERROR_KIND_LAGGED, ERROR_KIND_UNIMPLEMENTED,
    GetInitialTasksRequest, LaunchTaskRequest, RegisterExternalSessionRequest, SaveDraftRequest,
    SetMcpConfigPathRequest, StopTaskRequest, SubscribeTaskEventsRequest,
};
use ah_core::task_manager::{
    SaveDraftResult, SessionEvent, TaskLaunchParams, TaskLaunchResult, TaskManager, TaskStopResult,
};
use ah_domain_types::{AgentChoice, TaskExecution, TaskInfo};
use anyhow::Result;
use async_trait::async_trait;
use tokio::net::UnixStream;
use tokio::sync::{Mutex, broadcast, oneshot};
use tracing::warn;

const EVENT_CHANNEL_CAPACITY: usize = 256;

type ResponseSender = oneshot::Sender<ControlResponse>;
type WriterHalf = tokio::net::unix::OwnedWriteHalf;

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
    by_subscription: StdMutex<HashMap<u64, broadcast::Sender<SessionEvent>>>,
    by_task: StdMutex<HashMap<String, broadcast::Sender<SessionEvent>>>,
}

impl EventRoutes {
    fn new() -> Self {
        Self {
            by_subscription: StdMutex::new(HashMap::new()),
            by_task: StdMutex::new(HashMap::new()),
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
    pub async fn connect(stream: UnixStream) -> Result<Arc<Self>> {
        let (mut reader, writer) = stream.into_split();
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
            let sender_opt = events
                .by_subscription
                .lock()
                .expect("by_subscription lock")
                .get(&push.subscription_id)
                .cloned();
            if let Some(sender) = sender_opt {
                match serde_json::from_slice::<SessionEvent>(&push.event_json) {
                    Ok(event) => {
                        let _ = sender.send(event);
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
            task_id: task_id_owned.into_bytes(),
        });

        let pending = self.pending.clone();
        let events = self.events.clone();
        let writer = self.writer.clone();

        let (tx_resp, rx_resp) = oneshot::channel();
        pending.insert(id, tx_resp);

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
                        .insert(ack.subscription_id, sender);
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

    fn launch_commands(
        &self,
        _params: &TaskLaunchParams,
    ) -> Vec<ah_core::task_manager::TaskLaunchCommand> {
        // TODO(M5/M6/M7): launch_commands is a debugging surface used by
        // the TUI's "what would you launch?" inspector. Implementing it
        // requires shipping rendered command lines back from the daemon;
        // deferred to a later milestone.
        Vec::new()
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

    // prepare_session, task_status_watcher, and cleanup_arena_workspace
    // fall back to trait defaults. prepare_session is intentionally
    // stubbed in Pass A — Pass C is the natural place to wire it through
    // the control socket once the TUI's task-launch flow needs it.
    //
    // TODO(M5/M6/M7): wire task_status_watcher and cleanup_arena_workspace
    // through the control socket once the TUI consumers need them remotely.
}
