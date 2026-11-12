// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hosted workspaces are served by the executor that holds them.
//!
//! A hosted server never reads or writes its own filesystem for a tenant
//! (`specs/Hosted-Tenant-Isolation.md` design rule 11 and §"The server's own
//! filesystem"). A hosted session's workspace, and a hosted task's `.ah/` state
//! (loop state, task graph, memory, milestone and context files: workspace
//! files that agents edit directly, `specs/Agent-Memory.md`), are files on the
//! organization's executor. Every REST route that would touch them locally
//! resolves a [`HostedWorkspace`] instead and sends the operation to that
//! executor ([`ah_executor_control_proto::PullRpcRequest::Workspace`]).
//!
//! # Where a workspace is
//!
//! - **A session's workspace** is its mount path on the executor it was placed
//!   on (`hosted_executor_assignments`, read in the session organization's
//!   signed transaction through the hosted router).
//! - **A task's `.ah/` state** is in the task's workspace (`tasks.workspace_path`)
//!   on the task's executor: the executor its earliest placed session runs on,
//!   which is also the executor its sub-sessions prefer, because "the
//!   workspace it inherits exists only there"
//!   (`specs/Hosted-Tenant-Isolation.md` §"Paths"). Every hosted task places
//!   its root session atomically with the task, so a hosted task always has
//!   one. The state outlives the session: it is the workspace directory on the
//!   executor host, addressed through that session's placement.
//!
//! # Authorization and isolation
//!
//! Resolving a workspace is not authorization. Every caller has already
//! authorized the request the way the route does (the task or session read in
//! the caller's organization, the team rule), and resolves the placement in
//! that same organization's signed transaction: another organization's task
//! or session is never found, so it answers exactly as a missing one. The root
//! is taken from the server's own durable record, never from the request, and
//! every relative path passes
//! [`ah_executor_control_proto::workspace::validate_relative_path`] here and
//! again on the executor, which confines it below the root.
//!
//! # Availability
//!
//! An executor whose gateway lease is not live for the organization answers
//! `503 {"code": "executor_unavailable"}` before anything is enqueued, and so
//! does one that does not answer in time. Nothing ever falls back to the
//! server's disk.

use std::sync::Arc;

use ah_executor_control_proto::workspace::validate_relative_path;
use ah_executor_control_proto::{
    PullRpcRequest, PullRpcResponse, WorkspaceEntry, WorkspaceExpectation, WorkspaceInspection,
    WorkspaceOp, WorkspaceResult, WorkspaceScope,
};
use ah_local_db::{DEFAULT_CELL_ID, ExecutorGatewayStore, TenantContext};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

use crate::error::{ServerError, ServerResult};
use crate::executor_routing::{ExecutorPullClient, ExecutorRoute, PullClientError};
use crate::state::AppState;

/// Check, lexically, a workspace path a member names for a hosted task or
/// session: a path on the organization's executor, which this server never
/// resolves.
///
/// The executor is the boundary (it serves only the roots it declares, never
/// its own directories, and runs every operation as the session's identity —
/// `specs/Executor-Enrollment.md` §6.9 "Workspace roots"), and this server
/// does not know which roots those are. What it can refuse early, whatever the
/// executor's platform, is a path no executor serves: one that is empty, not
/// absolute (`/…` on Unix, `C:\…` or `C:/…` on Windows), has a `..`
/// component, or has a control character.
pub fn validate_executor_workspace_path(path: &str) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("workspace_path must not be empty".to_string());
    }
    if path.chars().any(char::is_control) {
        return Err(format!("workspace_path {path:?} has a control character"));
    }
    let bytes = path.as_bytes();
    let unix_absolute = bytes.first() == Some(&b'/') && bytes.get(1) != Some(&b'/');
    let drive_absolute = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    if !unix_absolute && !drive_absolute {
        return Err(format!(
            "workspace_path {path:?} must be an absolute path on the executor \
             (`/…`, or `C:\\…` on Windows)"
        ));
    }
    if path.split(['/', '\\']).any(|component| component == "..") {
        return Err(format!(
            "workspace_path {path:?} must not have a '..' component"
        ));
    }
    Ok(())
}

/// Whether this deployment serves workspaces from executors: every hosted
/// deployment (the server's own executor runs nothing there).
pub fn served_by_executors(state: &AppState) -> bool {
    !crate::hosted_placement::local_execution_allowed(&state.config)
}

/// A hosted workspace on the executor that holds it.
#[derive(Clone)]
pub struct HostedWorkspace {
    executor_id: String,
    executor_session_id: String,
    root: String,
    client: Arc<dyn ExecutorPullClient>,
}

impl std::fmt::Debug for HostedWorkspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostedWorkspace")
            .field("executor_id", &self.executor_id)
            .field("executor_session_id", &self.executor_session_id)
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

/// A file read from a hosted workspace.
#[derive(Debug, Clone)]
pub struct HostedFile {
    pub entry: WorkspaceEntry,
    pub bytes: Vec<u8>,
}

impl HostedWorkspace {
    /// The workspace that holds `task`'s `.ah/` state: the task's workspace on
    /// the executor its earliest placed session runs on.
    ///
    /// The caller has already read `task` in `tenant`'s organization.
    pub async fn for_task(
        state: &AppState,
        tenant: &TenantContext,
        task: &ah_local_db::TaskRecord,
    ) -> ServerResult<Self> {
        let task_id = task.id.0.as_str();
        let Some(root) = task.workspace_path.as_deref().filter(|root| !root.trim().is_empty())
        else {
            return Err(ServerError::BadRequest(format!(
                "Task {task_id} has no workspace path configured"
            )));
        };
        Self::for_task_at(state, tenant, task, root).await
    }

    /// A workspace at `root` on `task`'s executor (a workspace one of the
    /// task's sessions inherited, which lives on the same executor).
    pub async fn for_task_at(
        state: &AppState,
        tenant: &TenantContext,
        task: &ah_local_db::TaskRecord,
        root: &str,
    ) -> ServerResult<Self> {
        let task_id = task.id.0.as_str();
        if root.trim().is_empty() {
            return Err(ServerError::BadRequest(format!(
                "Task {task_id} has no workspace path configured"
            )));
        }
        if let Some(route) = task_route(state, tenant, task_id).await? {
            return Self::from_route(state, tenant, route, root).await;
        }
        Err(ServerError::ExecutorUnavailable {
            executor_id: String::new(),
            detail: format!(
                "task {task_id} has no session placed on an executor, so its workspace has no \
                 executor to be read from"
            ),
        })
    }

    /// The workspace of `session_id`, at `root` on the executor the session
    /// was placed on.
    ///
    /// The caller has already authorized the session in `tenant`'s
    /// organization.
    pub async fn for_session(
        state: &AppState,
        tenant: &TenantContext,
        session_id: &str,
        root: &str,
    ) -> ServerResult<Self> {
        if root.trim().is_empty() {
            return Err(ServerError::BadRequest(format!(
                "session {session_id} has no workspace path"
            )));
        }
        let Some(route) = route_for_tenant(state, tenant, session_id).await else {
            return Err(ServerError::ExecutorUnavailable {
                executor_id: String::new(),
                detail: format!(
                    "session {session_id} has no executor placement, so its workspace cannot be \
                     reached"
                ),
            });
        };
        Self::from_route(state, tenant, route, root).await
    }

    async fn from_route(
        state: &AppState,
        tenant: &TenantContext,
        route: (String, String, Arc<dyn ExecutorPullClient>),
        root: &str,
    ) -> ServerResult<Self> {
        let (executor_id, executor_session_id, client) = route;
        require_live_executor(state, tenant, &executor_id).await?;
        Ok(Self {
            executor_id,
            executor_session_id,
            root: root.to_string(),
            client,
        })
    }

    /// The executor that holds the workspace.
    pub fn executor_id(&self) -> &str {
        &self.executor_id
    }

    /// The workspace's path on its executor.
    pub fn root(&self) -> &str {
        &self.root
    }

    /// The session the operations act for (its placement key).
    pub fn session_id(&self) -> &str {
        &self.executor_session_id
    }

    async fn call(&self, op: WorkspaceOp) -> Result<WorkspaceResult, ServerError> {
        let operation = op.name();
        let request = PullRpcRequest::Workspace {
            session_id: self.executor_session_id.clone(),
            root: self.root.clone(),
            op,
        };
        match self.client.call(request).await {
            Ok(PullRpcResponse::Workspace { result }) => Ok(result),
            Ok(PullRpcResponse::Error(error)) => Err(self.responder_error(
                operation,
                PullClientError::Responder {
                    code: error.code,
                    message: error.message,
                },
            )),
            Ok(other) => Err(ServerError::Internal(format!(
                "executor {} answered the workspace {operation} with {other:?}",
                self.executor_id
            ))),
            Err(error) => Err(self.responder_error(operation, error)),
        }
    }

    fn responder_error(&self, operation: &str, error: PullClientError) -> ServerError {
        use ah_executor_control_proto::workspace::{
            PATH_REFUSED_CODE, PRECONDITION_FAILED_CODE, TOO_LARGE_CODE,
        };
        match error {
            PullClientError::Transport(detail) => ServerError::ExecutorUnavailable {
                executor_id: self.executor_id.clone(),
                detail: format!("the workspace {operation} did not reach the executor: {detail}"),
            },
            PullClientError::UnexpectedVariant { method } => ServerError::Internal(format!(
                "executor {} answered {method} with the wrong variant",
                self.executor_id
            )),
            PullClientError::Responder { code, message } => match code.as_str() {
                "not_found" => ServerError::NotFound(message),
                "bad_request" => ServerError::BadRequest(message),
                code if code == PATH_REFUSED_CODE => ServerError::BadRequest(format!(
                    "the executor refused the workspace path: {message}"
                )),
                code if code == ah_executor_control_proto::SESSION_IDENTITY_REFUSED_CODE => {
                    ServerError::BadRequest(format!(
                        "the executor refused the session identity the workspace's \
                         configuration names: {message}"
                    ))
                }
                code if code == PRECONDITION_FAILED_CODE => {
                    ServerError::PreconditionFailed(message)
                }
                // A guest-mode executor (Executor-Enrollment §3.1.1, Batch
                // K2c-1): the session's guest has ended, so its workspace is
                // gone with it.
                code if code == ah_executor_control_proto::guest::GUEST_SESSION_NOT_FOUND_CODE => {
                    ServerError::NotFound(format!(
                        "the session's guest on executor {} has ended: {message}",
                        self.executor_id
                    ))
                }
                // A guest-mode executor that cannot run or serve the session
                // in a guest refuses rather than serve it on the host.
                code if ah_executor_control_proto::guest::TERMINAL_GUEST_CODES.contains(&code) => {
                    ServerError::ExecutorUnavailable {
                        executor_id: self.executor_id.clone(),
                        detail: format!(
                            "the executor runs sessions in guests and refused the workspace \
                             {operation} ({code}): {message}"
                        ),
                    }
                }
                code if code == TOO_LARGE_CODE => ServerError::PayloadTooLarge(message),
                "not_implemented" => ServerError::ExecutorUnavailable {
                    executor_id: self.executor_id.clone(),
                    detail: format!(
                        "the executor cannot serve hosted workspaces (update it): {message}"
                    ),
                },
                // A durable command that ended without a result. When the
                // executor answered with an error, the gateway recorded it as
                // the command's failure detail (`{"error": code, "message": …}`)
                // and dead-lettered the command: that answer is the result.
                "dead_letter" | "expired" | "cancelled" | "failed" | "outcome_unknown" => {
                    match serde_json::from_str::<serde_json::Value>(&message).ok().and_then(
                        |detail| {
                            let code = detail.get("error")?.as_str()?.to_string();
                            let message = detail
                                .get("message")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            Some((code, message))
                        },
                    ) {
                        Some((inner, detail)) if !is_command_state(&inner) => self.responder_error(
                            operation,
                            PullClientError::Responder {
                                code: inner,
                                message: detail,
                            },
                        ),
                        _ => ServerError::ExecutorUnavailable {
                            executor_id: self.executor_id.clone(),
                            detail: format!(
                                "the workspace {operation} command ended {code}: {message}"
                            ),
                        },
                    }
                }
                _ => ServerError::Internal(format!(
                    "executor {} failed the workspace {operation} ({code}): {message}",
                    self.executor_id
                )),
            },
        }
    }

    /// Describe `path`; `None` when it does not exist.
    pub async fn stat(
        &self,
        scope: WorkspaceScope,
        path: &str,
    ) -> ServerResult<Option<WorkspaceEntry>> {
        validate(path, scope)?;
        match self
            .call(WorkspaceOp::Stat {
                scope,
                path: path.to_string(),
            })
            .await
        {
            Ok(WorkspaceResult::Entry(entry)) => Ok(Some(entry)),
            Ok(WorkspaceResult::Missing { .. }) => Ok(None),
            Ok(other) => Err(self.unexpected("stat", &other)),
            Err(ServerError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Read the regular file at `path`; `None` when it does not exist.
    pub async fn read(
        &self,
        scope: WorkspaceScope,
        path: &str,
        max_bytes: u64,
    ) -> ServerResult<Option<HostedFile>> {
        validate(path, scope)?;
        match self
            .call(WorkspaceOp::Read {
                scope,
                path: path.to_string(),
                max_bytes,
            })
            .await
        {
            Ok(WorkspaceResult::File { entry, bytes_b64 }) => {
                let bytes = B64.decode(bytes_b64.as_bytes()).map_err(|err| {
                    ServerError::Internal(format!(
                        "executor {} returned an undecodable file: {err}",
                        self.executor_id
                    ))
                })?;
                Ok(Some(HostedFile { entry, bytes }))
            }
            Ok(WorkspaceResult::Missing { .. }) => Ok(None),
            Ok(other) => Err(self.unexpected("read", &other)),
            Err(ServerError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Replace (or with `append`, extend) the `.ah/` file at `path`,
    /// compare-and-set against `expect`, refusing a result over `max_bytes`.
    pub async fn write(
        &self,
        path: &str,
        bytes: &[u8],
        append: bool,
        expect: Option<WorkspaceExpectation>,
        max_bytes: u64,
    ) -> ServerResult<WorkspaceEntry> {
        validate(path, WorkspaceScope::TaskState)?;
        match self
            .call(WorkspaceOp::Write {
                path: path.to_string(),
                bytes_b64: B64.encode(bytes),
                append,
                expect,
                max_bytes,
            })
            .await?
        {
            WorkspaceResult::Entry(entry) => Ok(entry),
            other => Err(self.unexpected("write", &other)),
        }
    }

    /// The entries below the directory `path`, `max_depth` levels deep;
    /// `None` when it does not exist. `""` lists the root
    /// ([`WorkspaceScope::Workspace`] only).
    pub async fn list(
        &self,
        scope: WorkspaceScope,
        path: &str,
        max_depth: u32,
        max_entries: u32,
    ) -> ServerResult<Option<Vec<WorkspaceEntry>>> {
        if !path.is_empty() {
            validate(path, scope)?;
        }
        match self
            .call(WorkspaceOp::List {
                scope,
                path: path.to_string(),
                max_depth,
                max_entries,
            })
            .await
        {
            Ok(WorkspaceResult::Listing { entries, .. }) => Ok(Some(entries)),
            Ok(WorkspaceResult::Missing { .. }) => Ok(None),
            Ok(other) => Err(self.unexpected("list", &other)),
            Err(ServerError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The entries below the directory `path`, `max_depth` levels deep, each
    /// regular file with its BLAKE3 (none for a file over the read limit), and
    /// whether the listing was truncated at `max_entries`; `None` when the
    /// directory does not exist.
    pub async fn list_hashed(
        &self,
        scope: WorkspaceScope,
        path: &str,
        max_depth: u32,
        max_entries: u32,
    ) -> ServerResult<Option<(Vec<WorkspaceEntry>, bool)>> {
        validate(path, scope)?;
        match self
            .call(WorkspaceOp::ListHashed {
                scope,
                path: path.to_string(),
                max_depth,
                max_entries,
            })
            .await
        {
            Ok(WorkspaceResult::Listing { entries, truncated }) => Ok(Some((entries, truncated))),
            Ok(WorkspaceResult::Missing { .. }) => Ok(None),
            Ok(other) => Err(self.unexpected("list_hashed", &other)),
            Err(ServerError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Remove the `.ah/` file at `path`, compare-and-set against `expect`
    /// (`None` removes whatever regular file is there). A file already absent
    /// is not an error unless `expect` names content.
    pub async fn remove(
        &self,
        path: &str,
        expect: Option<WorkspaceExpectation>,
    ) -> ServerResult<()> {
        validate(path, WorkspaceScope::TaskState)?;
        match self
            .call(WorkspaceOp::Remove {
                path: path.to_string(),
                expect,
            })
            .await?
        {
            WorkspaceResult::Missing { .. } => Ok(()),
            other => Err(self.unexpected("remove", &other)),
        }
    }

    /// Run `inspection` on the executor and decode its REST contract body.
    pub async fn inspect<T: serde::de::DeserializeOwned>(
        &self,
        inspection: WorkspaceInspection,
    ) -> ServerResult<T> {
        let result = self.call(WorkspaceOp::Inspect { inspection }).await?;
        self.json(result, "inspect")
    }

    /// Run an operation that answers a JSON body (an inspection-like write such
    /// as a milestone append, or a snapshot operation).
    pub async fn call_json<T: serde::de::DeserializeOwned>(
        &self,
        op: WorkspaceOp,
    ) -> ServerResult<T> {
        let operation = op.name();
        let result = self.call(op).await?;
        self.json(result, operation)
    }

    /// Read one blob of one of the session's snapshots.
    pub async fn snapshot_blob(
        &self,
        snapshot_id: &str,
        algorithm: &str,
        hash: &str,
    ) -> ServerResult<Vec<u8>> {
        match self
            .call(WorkspaceOp::SnapshotBlob {
                snapshot_id: snapshot_id.to_string(),
                algorithm: algorithm.to_string(),
                hash: hash.to_string(),
            })
            .await?
        {
            WorkspaceResult::Bytes { bytes_b64 } => {
                B64.decode(bytes_b64.as_bytes()).map_err(|err| {
                    ServerError::Internal(format!(
                        "executor {} returned an undecodable blob: {err}",
                        self.executor_id
                    ))
                })
            }
            other => Err(self.unexpected("snapshot_blob", &other)),
        }
    }

    fn json<T: serde::de::DeserializeOwned>(
        &self,
        result: WorkspaceResult,
        operation: &str,
    ) -> ServerResult<T> {
        match result {
            WorkspaceResult::Json { body_json } => {
                serde_json::from_str(&body_json).map_err(|err| {
                    ServerError::Internal(format!(
                        "executor {} returned an undecodable {operation} body: {err}",
                        self.executor_id
                    ))
                })
            }
            other => Err(self.unexpected(operation, &other)),
        }
    }

    fn unexpected(&self, operation: &str, result: &WorkspaceResult) -> ServerError {
        ServerError::Internal(format!(
            "executor {} answered the workspace {operation} with {result:?}",
            self.executor_id
        ))
    }
}

/// Whether `code` names a durable command state rather than an executor's
/// answer.
fn is_command_state(code: &str) -> bool {
    matches!(
        code,
        "dead_letter" | "expired" | "cancelled" | "failed" | "outcome_unknown"
    )
}

/// Refuse a path the executor would refuse, before anything is sent.
fn validate(path: &str, scope: WorkspaceScope) -> ServerResult<()> {
    validate_relative_path(path, scope)
        .map(|_| ())
        .map_err(|refusal| ServerError::BadRequest(format!("invalid workspace path: {refusal}")))
}

/// The placement that holds `task_id`'s state: its earliest placed session's,
/// in `tenant`'s signed transaction (`None` for a task with no placed session).
async fn task_route(
    state: &AppState,
    tenant: &TenantContext,
    task_id: &str,
) -> ServerResult<Option<(String, String, Arc<dyn ExecutorPullClient>)>> {
    let mut sessions = crate::handlers::sdk::task_sessions(state, tenant, task_id).await?;
    sessions.sort_by(|left, right| {
        left.created_at.cmp(&right.created_at).then_with(|| left.id.cmp(&right.id))
    });
    for session in &sessions {
        if let Some(route) = route_for_tenant(state, tenant, &session.id).await {
            return Ok(Some(route));
        }
    }
    Ok(None)
}

/// The executor that holds `task_id`'s `.ah/` state (the executor its earliest
/// placed session runs on, [`HostedWorkspace::for_task`]), without asking
/// whether it is connected; `None` for a task with no placed session.
///
/// Each placement is read in `tenant`'s signed transaction, and a read that
/// fails is an error, never "no placement": the task state sync decides from
/// this whether a session runs on another executor than its task's, and
/// skipping a placement it could not read would name a later session's
/// executor as the task's and silently drop that session's sync.
pub async fn task_executor_id(
    state: &AppState,
    tenant: &TenantContext,
    task_id: &str,
) -> ServerResult<Option<String>> {
    let mut sessions = crate::handlers::sdk::task_sessions(state, tenant, task_id).await?;
    sessions.sort_by(|left, right| {
        left.created_at.cmp(&right.created_at).then_with(|| left.id.cmp(&right.id))
    });
    let session_ids = sessions.into_iter().map(|session| session.id).collect::<Vec<_>>();
    crate::hosted_placement::task_executor(state, tenant, &session_ids).await
}

/// The executor placement of `session_id`, read in `tenant`'s signed
/// transaction by the hosted router: `(executor id, executor session id,
/// client)`.
async fn route_for_tenant(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
) -> Option<(String, String, Arc<dyn ExecutorPullClient>)> {
    let router = state.executor_session_router.as_ref()?;
    match router.route_session_for_tenant(tenant, session_id).await? {
        ExecutorRoute::Executor {
            executor_id,
            executor_session_id,
            client,
        } => Some((executor_id, executor_session_id, client)),
        ExecutorRoute::Local => None,
    }
}

/// Refuse at once when the executor holds no live gateway lease for the
/// organization: a command for it would only wait out its timeout.
async fn require_live_executor(
    state: &AppState,
    tenant: &TenantContext,
    executor_id: &str,
) -> ServerResult<()> {
    let org_id = tenant.org_id().as_ref();
    let unavailable = |detail: String| {
        tracing::error!(org_id = %org_id, error = %detail, "hosted executor liveness is unavailable");
        ServerError::ServiceUnavailable(
            "Hosted executor presence is temporarily unavailable".to_string(),
        )
    };
    let mut tx = state
        .db
        .begin_tenant_tx(org_id)
        .await
        .map_err(|err| unavailable(err.to_string()))?;
    let live = ExecutorGatewayStore::active_for_team_on(
        &mut tx,
        DEFAULT_CELL_ID,
        org_id,
        None,
        chrono::Utc::now().timestamp(),
        Some(executor_id),
    )
    .await
    .map_err(|err| unavailable(err.to_string()))?;
    tx.commit().await.map_err(|err| unavailable(err.to_string()))?;
    if live.is_none() {
        return Err(ServerError::ExecutorUnavailable {
            executor_id: executor_id.to_string(),
            detail: "the executor that holds this workspace is not connected".to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate_executor_workspace_path;

    /// A hosted workspace path is a path on the executor, judged by no
    /// particular platform: a Unix or a Windows absolute path is accepted on
    /// any server, and an empty, relative, `..`-climbing or control-character
    /// path is refused before anything reaches an executor.
    #[test]
    #[serial_test::parallel(env)]
    fn a_hosted_workspace_path_is_checked_lexically_for_any_executor_platform() {
        for accepted in [
            "/home/agent/repo",
            "/",
            r"C:\Users\alice\repo",
            "d:/work/repo",
        ] {
            assert!(
                validate_executor_workspace_path(accepted).is_ok(),
                "{accepted}"
            );
        }
        for refused in [
            "",
            "   ",
            "repo",
            "./repo",
            "//server/share/repo",
            r"\\server\share\repo",
            "C:repo",
            "/home/agent/../root",
            r"C:\Users\..\Windows",
            "/home/agent/repo\n",
            "/home/agent/re\u{0}po",
        ] {
            assert!(
                validate_executor_workspace_path(refused).is_err(),
                "{refused:?}"
            );
        }
    }
}
