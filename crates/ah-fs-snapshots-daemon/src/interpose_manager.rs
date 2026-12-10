// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod platform {
    use std::ffi::CString;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use serde_json::json;
    use tokio::process::{Child, Command};
    use tokio::sync::Mutex;
    use tokio::task::JoinHandle;
    use tokio::time::{Duration, Instant, sleep, timeout};
    use tokio_util::sync::CancellationToken;
    use tracing::{debug, info, warn};

    use crate::helper_bin::{INTERPOSE_DAEMON, is_terminal_spawn_error};
    use crate::supervisor_process::{
        OwnedSupervisor, ProcessGroupGuard, TRANSPORT_TERMINATION_POLICY, configure_owned_process,
        terminate_and_reap,
    };
    use crate::types::{
        AgentHarborFsFuseState, AgentHarborFsInterposeMountHints,
        AgentHarborFsInterposeMountRequest, AgentHarborFsInterposeStatusData,
    };

    const DEFAULT_RUNTIME_DIR: &str = "/tmp/agentharborfs-interpose";
    const DEFAULT_TIMEOUT_MS: u32 = 5_000;
    const BACKOFF_MIN: Duration = Duration::from_secs(1);
    const BACKOFF_MAX: Duration = Duration::from_secs(30);
    const CLEANUP_RETRY_DELAY: Duration = Duration::from_millis(250);
    const BACKSTORE_CLEANUP_POLL: Duration = Duration::from_secs(1);
    const SUPERVISOR_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

    #[derive(Debug, thiserror::Error)]
    pub enum InterposeError {
        #[error("failed to prepare runtime: {0}")]
        Runtime(String),
        #[error("failed to spawn agentharborfs-daemon: {0}")]
        Spawn(String),
        /// `agentharborfs-daemon` cannot be resolved, or its resolved path
        /// cannot be executed. Terminal: retrying cannot succeed.
        #[error("{0}")]
        HelperUnavailable(String),
        #[error("daemon did not become ready within {0:?}")]
        ReadyTimeout(Duration),
        #[error("operation cancelled")]
        Cancelled,
        #[error("I/O error: {0}")]
        Io(#[from] std::io::Error),
    }

    impl InterposeError {
        fn runtime<E: Into<String>>(msg: E) -> Self {
            Self::Runtime(msg.into())
        }
    }

    /// The snapshots daemon's AgentHarborFS interpose supervisor: any number
    /// of interpose sessions, each an `agentharborfs-daemon` serving one
    /// repository from its own runtime directory and socket.
    ///
    /// Sessions are independent. A mount that matches a running session
    /// (same repository, same runtime hints) reuses it; one whose runtime
    /// directory or socket aliases a live session is refused; any other
    /// starts a session beside the others. Nothing is replaced: a session
    /// ends only when it is unmounted by its socket, or with every other one
    /// when the daemon shuts down (`specs/CLI/snapshot.md` § `ah branch
    /// exec`, "The binding belongs to the branch": the daemon "stops when
    /// `ah branch delete` reclaims the branch";
    /// `issues/2026-11-26-the-interpose-supervisor-serves-one-session-so-a-second-interpose-branch-ends-the-first.org`).
    pub struct AgentHarborFsInterposeManager {
        /// Serializes lifecycle transitions without making status calls wait for
        /// a transport to start or stop.
        lifecycle: Mutex<()>,
        state: Mutex<InterposeState>,
        /// Where helper resolution looks for `agentharborfs-daemon` instead
        /// of the daemon's own `current_exe()` directory. `None` (the only
        /// value outside tests) means the real `current_exe()` directory; the
        /// test constructor sets it so "absent everywhere" is deterministic
        /// even when a built helper sits beside the test binary.
        helper_exe_dir_override: Option<PathBuf>,
    }

    struct InterposeState {
        /// The sessions callers may use, oldest first.
        sessions: Vec<Arc<ManagedInterposeSession>>,
        /// Candidates still starting, rejected candidates, and sessions being
        /// shut down. Every lifecycle operation finishes cleaning these
        /// before it starts another supervisor, and each stays owned (so a
        /// later unmount reaps it) until its cleanup succeeds.
        pending: Vec<Arc<ManagedInterposeSession>>,
    }

    impl InterposeState {
        fn all(&self) -> impl Iterator<Item = &Arc<ManagedInterposeSession>> {
            self.sessions.iter().chain(self.pending.iter())
        }

        fn forget(&mut self, finished: &Arc<ManagedInterposeSession>) {
            self.sessions.retain(|owned| !Arc::ptr_eq(owned, finished));
            self.pending.retain(|owned| !Arc::ptr_eq(owned, finished));
        }
    }

    impl AgentHarborFsInterposeManager {
        pub fn new() -> Self {
            debug!(
                operation = "interpose_manager_new",
                "Creating new AgentHarborFsInterposeManager"
            );
            Self {
                lifecycle: Mutex::new(()),
                state: Mutex::new(InterposeState {
                    sessions: Vec::new(),
                    pending: Vec::new(),
                }),
                helper_exe_dir_override: None,
            }
        }

        /// A manager that resolves its helper as if the daemon ran from
        /// `exe_dir` (see [`Self::helper_exe_dir_override`]).
        #[cfg(test)]
        fn with_helper_exe_dir(exe_dir: PathBuf) -> Self {
            Self {
                helper_exe_dir_override: Some(exe_dir),
                ..Self::new()
            }
        }

        pub async fn mount(
            &self,
            mut request: AgentHarborFsInterposeMountRequest,
            hints: Option<AgentHarborFsInterposeMountHints>,
            log_level: &str,
            log_to_file: bool,
            log_dir: &std::path::Path,
            session_id: &str,
        ) -> Result<AgentHarborFsInterposeStatusData, InterposeError> {
            debug!(operation = "interpose_mount_start", repo_root_len = %request.repo_root.len(), has_hints = %hints.is_some(), "Starting interpose mount operation");

            if request.mount_timeout_ms == 0 {
                request.mount_timeout_ms = DEFAULT_TIMEOUT_MS;
            }

            let repo_path = path_from_bytes(&request.repo_root)?;
            let normalized_root = normalize_repo_root(&repo_path);
            if !normalized_root.exists() {
                return Err(InterposeError::runtime(format!(
                    "repository root does not exist: {}",
                    normalized_root.display()
                )));
            }
            if !normalized_root.is_dir() {
                return Err(InterposeError::runtime(format!(
                    "repository root is not a directory: {}",
                    normalized_root.display()
                )));
            }
            request.repo_root = normalized_root.to_string_lossy().into_owned().into_bytes();
            let hint_paths = MountHintPaths::from_option(hints.as_ref())?;
            let hint_signature = MountHintSignature::from_paths(&hint_paths);

            let _lifecycle = self.lifecycle.lock().await;

            // A cancelled mount or an earlier shutdown may have left
            // supervisors in the pending list. Finish that cleanup before
            // creating another candidate.
            self.cleanup_pending().await.map_err(|error| {
                InterposeError::runtime(format!(
                    "previous interpose transport cleanup is unresolved: {error}"
                ))
            })?;
            self.cleanup_cancelled_sessions().await?;

            let existing = {
                let state = self.state.lock().await;
                state.sessions.iter().find(|s| s.matches(&request, &hint_signature)).cloned()
            };
            if let Some(existing) = existing {
                // Callers only observe a ready session.
                let timeout = Duration::from_millis(request.mount_timeout_ms as u64);
                return existing.wait_until_ready(timeout).await;
            }

            // Two live sessions cannot share a runtime root (PID/status
            // files) or socket: refuse an aliasing request while every
            // running session is still untouched.
            let layout = InterposeRuntimeLayout::resolve(
                hint_paths.runtime_dir.as_deref(),
                hint_paths.socket_path.as_deref(),
            );
            {
                let state = self.state.lock().await;
                let aliased = state.all().find(|s| s.runtime.conflicts_with(&layout)).cloned();
                if let Some(existing) = aliased {
                    return Err(InterposeError::runtime(format!(
                        "cannot start an interpose session for {}: its runtime {} or socket {} \
                         aliases the active session for {}; unmount it first or provide \
                         disjoint runtime/socket hints",
                        normalized_root.display(),
                        layout.root.display(),
                        layout.socket_path.display(),
                        existing.repo_root_string(),
                    )));
                }
            }

            // Resolve the helper before provisioning any runtime state. A
            // missing `agentharborfs-daemon` is terminal and
            // operator-actionable: the caller gets the searched candidates
            // now, not the readiness timeout after the supervisor has retried
            // the spawn `ENOENT` for 5 s (FS-Snapshots-Overview.md § "How the
            // daemon resolves its helper binaries"). The supervisor spawns
            // this resolved path and never re-resolves by `PATH`.
            let daemon_bin = match &self.helper_exe_dir_override {
                Some(dir) => INTERPOSE_DAEMON.locate_from(Some(dir)),
                None => INTERPOSE_DAEMON.locate(),
            }
            .map_err(InterposeError::HelperUnavailable)?;
            debug!(operation = "interpose_mount_daemon_bin_resolved", daemon_bin = %daemon_bin.display(), "Resolved agentharborfs-daemon binary");

            // Hold the state lock through synchronous preparation, supervisor
            // creation, and registration. Once the task exists there is no
            // await before `pending` owns it.
            let session = {
                let mut state = self.state.lock().await;
                let runtime = Arc::new(InterposeRuntimePaths::prepare(
                    &normalized_root,
                    request.uid,
                    request.gid,
                    layout,
                )?);
                let session = Arc::new(ManagedInterposeSession::start(
                    request.clone(),
                    daemon_bin,
                    runtime,
                    hint_signature,
                    LogConfig::new(log_level, log_to_file, log_dir),
                    session_id,
                ));
                state.pending.push(session.clone());
                session
            };
            let mut candidate_guard = CandidateShutdownGuard::new(session.clone());

            let timeout = Duration::from_millis(request.mount_timeout_ms as u64);
            match session.wait_until_ready(timeout).await {
                Ok(status) => {
                    // The candidate joins the running sessions in one
                    // non-awaiting state transition.
                    {
                        let mut state = self.state.lock().await;
                        let before = state.pending.len();
                        state.pending.retain(|owned| !Arc::ptr_eq(owned, &session));
                        if state.pending.len() == before {
                            return Err(InterposeError::runtime(
                                "interpose session candidate lost manager ownership",
                            ));
                        }
                        state.sessions.push(session.clone());
                    }
                    candidate_guard.disarm();
                    Ok(status)
                }
                Err(err) => {
                    session.request_shutdown();
                    candidate_guard.disarm();
                    match self.cleanup_pending().await {
                        Ok(()) => Err(err),
                        Err(cleanup_error) => Err(InterposeError::runtime(format!(
                            "{err}; failed to clean up rejected interpose session: \
                             {cleanup_error}"
                        ))),
                    }
                }
            }
        }

        /// Unmount every session, running or pending: the daemon's own
        /// shutdown, and an unaddressed unmount request from an older client.
        pub async fn unmount(&self) -> Result<(), InterposeError> {
            let _lifecycle = self.lifecycle.lock().await;
            let owned: Vec<Arc<ManagedInterposeSession>> =
                self.state.lock().await.all().cloned().collect();
            self.shut_down(owned).await
        }

        /// Unmount the session whose socket is `socket`, leaving every other
        /// one running. Unmounting a session that is not running is no
        /// error: it is already gone.
        pub async fn unmount_session(&self, socket: &Path) -> Result<(), InterposeError> {
            let _lifecycle = self.lifecycle.lock().await;
            let owned: Vec<Arc<ManagedInterposeSession>> = self
                .state
                .lock()
                .await
                .all()
                .filter(|session| paths_alias(&session.runtime.socket_path, socket))
                .cloned()
                .collect();
            self.shut_down(owned).await
        }

        /// Shut `sessions` down together and forget each that finished.
        /// Cancellation is synchronous and happens before the first cleanup
        /// await, so dropping this future cannot leave any of them running
        /// normally; one whose cleanup failed stays owned.
        async fn shut_down(
            &self,
            sessions: Vec<Arc<ManagedInterposeSession>>,
        ) -> Result<(), InterposeError> {
            for session in &sessions {
                session.request_shutdown();
            }
            let results =
                futures::future::join_all(sessions.iter().map(|session| session.shutdown())).await;
            let mut errors = Vec::new();
            {
                let mut state = self.state.lock().await;
                for (session, result) in sessions.iter().zip(results) {
                    match result {
                        Ok(()) => state.forget(session),
                        Err(error) => errors.push(error.to_string()),
                    }
                }
            }
            if errors.is_empty() {
                Ok(())
            } else {
                Err(InterposeError::runtime(errors.join("; ")))
            }
        }

        /// Whether a supervisor is registered: a running session, or a
        /// candidate or retiring one still being cleaned up. All are live
        /// work for the idle-exit predicate.
        pub async fn has_live_session(&self) -> bool {
            self.live_session_count().await > 0
        }

        /// How many supervisors are registered, running or pending, for the
        /// reports that name what holds the daemon.
        pub async fn live_session_count(&self) -> usize {
            let state = self.state.lock().await;
            state.sessions.len() + state.pending.len()
        }

        /// The status of the newest session (an unaddressed status request
        /// from an older client), or `Unmounted` when none runs.
        pub async fn status(&self) -> AgentHarborFsInterposeStatusData {
            let session = {
                let state = self.state.lock().await;
                state.sessions.last().cloned().or_else(|| state.pending.last().cloned())
            };
            match session {
                Some(session) => session.snapshot().await,
                None => unmounted_status(),
            }
        }

        /// The status of the session whose socket is `socket`, or
        /// `Unmounted` when no such session runs.
        pub async fn status_of(&self, socket: &Path) -> AgentHarborFsInterposeStatusData {
            let session = {
                let state = self.state.lock().await;
                let found = state
                    .all()
                    .find(|session| paths_alias(&session.runtime.socket_path, socket))
                    .cloned();
                found
            };
            match session {
                Some(session) => session.snapshot().await,
                None => unmounted_status(),
            }
        }

        async fn cleanup_pending(&self) -> Result<(), InterposeError> {
            let pending: Vec<Arc<ManagedInterposeSession>> =
                self.state.lock().await.pending.clone();
            self.shut_down(pending).await
        }

        async fn cleanup_cancelled_sessions(&self) -> Result<(), InterposeError> {
            let cancelled: Vec<Arc<ManagedInterposeSession>> = self
                .state
                .lock()
                .await
                .sessions
                .iter()
                .filter(|session| session.shutdown_requested())
                .cloned()
                .collect();
            self.shut_down(cancelled).await.map_err(|error| {
                InterposeError::runtime(format!(
                    "previously requested interpose shutdown is unresolved: {error}"
                ))
            })
        }
    }

    fn unmounted_status() -> AgentHarborFsInterposeStatusData {
        AgentHarborFsInterposeStatusData {
            state: AgentHarborFsFuseState::Unmounted.as_code(),
            socket_path: Vec::new(),
            pid: 0,
            restart_count: 0,
            log_path: runtime_dir_from_env()
                .join("agentharborfs-daemon.log")
                .to_string_lossy()
                .into_owned()
                .into_bytes(),
            runtime_dir: runtime_dir_from_env().to_string_lossy().into_owned().into_bytes(),
            last_error: Vec::new(),
            repo_root: Vec::new(),
            backstore_root: Vec::new(),
            branch_view_root: Vec::new(),
        }
    }

    impl Default for AgentHarborFsInterposeManager {
        fn default() -> Self {
            Self::new()
        }
    }

    /// Cancels an uncommitted candidate when its mounting future is dropped.
    /// The manager's `pending` slot still owns the task and process tree; this
    /// guard only ensures that an abandoned candidate starts cleaning itself.
    struct CandidateShutdownGuard {
        session: Arc<ManagedInterposeSession>,
        armed: bool,
    }

    impl CandidateShutdownGuard {
        fn new(session: Arc<ManagedInterposeSession>) -> Self {
            Self {
                session,
                armed: true,
            }
        }

        fn disarm(&mut self) {
            self.armed = false;
        }
    }

    impl Drop for CandidateShutdownGuard {
        fn drop(&mut self) {
            if self.armed {
                self.session.request_shutdown();
            }
        }
    }

    struct ManagedInterposeSession {
        spec: AgentHarborFsInterposeMountRequest,
        hint_signature: MountHintSignature,
        runtime: Arc<InterposeRuntimePaths>,
        status: Arc<Mutex<InterposeSupervisorSnapshot>>,
        shutdown: CancellationToken,
        supervisor: OwnedSupervisor,
    }

    impl ManagedInterposeSession {
        fn start(
            spec: AgentHarborFsInterposeMountRequest,
            daemon_bin: PathBuf,
            runtime: Arc<InterposeRuntimePaths>,
            hint_signature: MountHintSignature,
            log_config: LogConfig,
            session_id: &str,
        ) -> Self {
            let status = Arc::new(Mutex::new(InterposeSupervisorSnapshot::new(&spec)));
            let shutdown = CancellationToken::new();
            let supervisor = tokio::spawn(supervisor_loop(
                spec.clone(),
                daemon_bin,
                runtime.clone(),
                status.clone(),
                shutdown.clone(),
                log_config.clone(),
                session_id.to_string(),
            ));

            Self {
                spec,
                hint_signature,
                runtime,
                status,
                shutdown,
                supervisor: OwnedSupervisor::new(supervisor),
            }
        }

        fn matches(
            &self,
            other: &AgentHarborFsInterposeMountRequest,
            other_hints: &MountHintSignature,
        ) -> bool {
            let left = path_from_bytes(&self.spec.repo_root).map(|p| normalize_repo_root(&p));
            let right = path_from_bytes(&other.repo_root).map(|p| normalize_repo_root(&p));
            matches!((left, right), (Ok(a), Ok(b)) if a == b) && self.hint_signature == *other_hints
        }

        fn repo_root_string(&self) -> String {
            String::from_utf8_lossy(&self.spec.repo_root).to_string()
        }

        async fn snapshot(&self) -> AgentHarborFsInterposeStatusData {
            let snapshot = self.status.lock().await.clone();
            snapshot.to_status(&self.runtime)
        }

        async fn wait_until_ready(
            self: &Arc<Self>,
            timeout: Duration,
        ) -> Result<AgentHarborFsInterposeStatusData, InterposeError> {
            let start = Instant::now();
            loop {
                let snapshot = self.status.lock().await.clone();
                match snapshot.state {
                    AgentHarborFsFuseState::Running => {
                        return Ok(snapshot.to_status(&self.runtime));
                    }
                    AgentHarborFsFuseState::Failed => {
                        return Err(InterposeError::runtime(
                            String::from_utf8_lossy(&snapshot.last_error).to_string(),
                        ));
                    }
                    _ => {
                        if start.elapsed() >= timeout {
                            return Err(InterposeError::ReadyTimeout(timeout));
                        }
                    }
                }
                sleep(Duration::from_millis(200)).await;
            }
        }

        async fn shutdown(self: &Arc<Self>) -> Result<(), InterposeError> {
            self.request_shutdown();
            self.supervisor
                .wait(SUPERVISOR_SHUTDOWN_TIMEOUT, "interpose")
                .await
                .map_err(InterposeError::runtime)
        }

        fn request_shutdown(&self) {
            self.shutdown.cancel();
        }

        fn shutdown_requested(&self) -> bool {
            self.shutdown.is_cancelled()
        }
    }

    impl Drop for ManagedInterposeSession {
        fn drop(&mut self) {
            // The explicit shutdown path awaits the task. This fallback covers
            // cancellation while a replacement session is being installed.
            self.shutdown.cancel();
        }
    }

    #[derive(Clone)]
    struct InterposeSupervisorSnapshot {
        state: AgentHarborFsFuseState,
        pid: u64,
        restart_count: u32,
        last_error: Vec<u8>,
        repo_root: Vec<u8>,
    }

    impl InterposeSupervisorSnapshot {
        fn new(spec: &AgentHarborFsInterposeMountRequest) -> Self {
            Self {
                state: AgentHarborFsFuseState::Starting,
                pid: 0,
                restart_count: 0,
                last_error: Vec::new(),
                repo_root: spec.repo_root.clone(),
            }
        }

        fn to_status(&self, runtime: &InterposeRuntimePaths) -> AgentHarborFsInterposeStatusData {
            AgentHarborFsInterposeStatusData {
                state: self.state.as_code(),
                socket_path: runtime.socket_path.to_string_lossy().into_owned().into_bytes(),
                pid: self.pid,
                restart_count: self.restart_count,
                log_path: runtime.log_path.to_string_lossy().into_owned().into_bytes(),
                runtime_dir: runtime.root.to_string_lossy().into_owned().into_bytes(),
                last_error: self.last_error.clone(),
                repo_root: self.repo_root.clone(),
                backstore_root: runtime.backstore_root.to_string_lossy().into_owned().into_bytes(),
                branch_view_root: runtime
                    .branch_view_root()
                    .map(|view| view.to_string_lossy().into_owned().into_bytes())
                    .unwrap_or_default(),
            }
        }
    }

    struct InterposeRuntimePaths {
        root: PathBuf,
        socket_path: PathBuf,
        backstore_root: PathBuf,
        pid_path: PathBuf,
        status_path: PathBuf,
        log_path: PathBuf,
        owner_uid: u32,
        owner_gid: u32,
    }

    struct InterposeRuntimeLayout {
        root: PathBuf,
        socket_path: PathBuf,
    }

    impl InterposeRuntimeLayout {
        /// Resolve shared runtime paths without creating directories, removing
        /// sockets, or rewriting metadata owned by a running session.
        fn resolve(runtime_hint: Option<&Path>, socket_hint: Option<&Path>) -> Self {
            let mut root = runtime_hint.map(PathBuf::from).unwrap_or_else(runtime_dir_from_env);
            if root.as_os_str().is_empty() {
                root = runtime_dir_from_env();
            }

            if runtime_hint.is_none() {
                if let Some(parent) = socket_hint.and_then(Path::parent) {
                    if !parent.as_os_str().is_empty() {
                        root = parent.to_path_buf();
                    }
                }
            }

            let socket_path = socket_hint
                .map(PathBuf::from)
                .unwrap_or_else(|| root.join("agentharborfs.sock"));
            Self { root, socket_path }
        }
    }

    impl InterposeRuntimePaths {
        fn prepare(
            repo_root: &Path,
            uid: u32,
            gid: u32,
            layout: InterposeRuntimeLayout,
        ) -> Result<Self, InterposeError> {
            let InterposeRuntimeLayout { root, socket_path } = layout;
            std::fs::create_dir_all(&root)?;
            if let Some(parent) = socket_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let backstore_root = root.join(unique_backstore_dir_name());
            std::fs::create_dir_all(&backstore_root)?;

            let runtime = Self {
                root: root.clone(),
                socket_path,
                backstore_root,
                pid_path: root.join("agentharborfs-daemon.pid"),
                status_path: root.join("status.json"),
                log_path: root.join("agentharborfs-daemon.log"),
                owner_uid: uid,
                owner_gid: gid,
            };

            runtime.clear_socket()?;
            runtime.persist_repo_root(repo_root);
            runtime.ensure_runtime_perms();
            Ok(runtime)
        }

        /// Where the daemon mounts the session's branch view (Linux): inside
        /// the store directory, so removing the store removes it.
        /// `AgentHarborFS-Persistence.md` § The interpose transport.
        fn branch_view_root(&self) -> Option<PathBuf> {
            cfg!(target_os = "linux").then(|| branch_view_root_of(&self.backstore_root))
        }

        fn conflicts_with(&self, candidate: &InterposeRuntimeLayout) -> bool {
            paths_alias(&self.root, &candidate.root)
                || paths_alias(&self.socket_path, &candidate.socket_path)
        }

        fn persist_repo_root(&self, repo_root: &Path) {
            let doc = json!({
                "repo_root": repo_root.to_string_lossy(),
            });
            let path = self.root.join("repo.json");
            let _ = std::fs::write(&path, doc.to_string());
            self.fix_path_perms(&path);
        }

        fn persist_status(&self, status: &AgentHarborFsInterposeStatusData) {
            let doc = json!({
                "state": state_label(AgentHarborFsFuseState::from_code(status.state)),
                "socket_path": String::from_utf8_lossy(&status.socket_path),
                "pid": status.pid,
                "restart_count": status.restart_count,
                "log_path": String::from_utf8_lossy(&status.log_path),
                "runtime_dir": String::from_utf8_lossy(&status.runtime_dir),
                "repo_root": String::from_utf8_lossy(&status.repo_root),
                "last_error": if status.last_error.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::Value::String(String::from_utf8_lossy(&status.last_error).into())
                },
            });

            if let Err(err) = std::fs::write(&self.status_path, doc.to_string()) {
                warn!(error = %err, path = %self.status_path.display(), "failed to persist interpose status");
            }
            self.fix_path_perms(&self.status_path);
        }

        fn persist_pid(&self, pid: u32) {
            if let Err(err) = std::fs::write(&self.pid_path, pid.to_string()) {
                warn!(error = %err, path = %self.pid_path.display(), "failed to persist interpose pid");
            }
            self.fix_path_perms(&self.pid_path);
        }

        fn clear_pid(&self) -> io::Result<()> {
            remove_file_if_exists(&self.pid_path)
        }

        fn clear_socket(&self) -> io::Result<()> {
            remove_file_if_exists(&self.socket_path)
        }

        /// Reclaim the session's runtime directory once its daemon, socket,
        /// PID file and backstore are gone: the files this supervisor wrote
        /// there (status, repository record, daemon log) and then the
        /// directory itself, which is removed only when nothing else is left
        /// in it (a runtime directory a caller named holds nothing of
        /// anyone else's after this, or it stays). A session's runtime
        /// directory goes with the session
        /// (`specs/CLI/snapshot.md` § `ah branch exec`, "The binding belongs
        /// to the branch").
        fn reclaim_root(&self) {
            for path in [
                &self.status_path,
                &self.root.join("repo.json"),
                &self.log_path,
            ] {
                if let Err(error) = remove_file_if_exists(path) {
                    warn!(error = %error, path = %path.display(), "failed to remove an interpose runtime file");
                }
            }
            match std::fs::remove_dir(&self.root) {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(error) => {
                    warn!(error = %error, path = %self.root.display(), "failed to remove the interpose runtime directory");
                }
            }
        }

        fn ensure_runtime_perms(&self) {
            self.fix_path_perms(&self.root);
            self.fix_path_perms(&self.backstore_root);
        }

        fn fix_path_perms(&self, path: &Path) {
            if let Err(err) = set_owner_mode(path, self.owner_uid, self.owner_gid, path.is_dir()) {
                warn!(error = %err, path = %path.display(), "failed to adjust permissions");
            }
        }
    }

    #[derive(Clone)]
    struct LogConfig {
        level: String,
        to_file: bool,
        dir: PathBuf,
    }

    impl LogConfig {
        fn new(level: &str, to_file: bool, dir: &Path) -> Self {
            Self {
                level: level.to_string(),
                to_file,
                dir: dir.to_path_buf(),
            }
        }

        fn level(&self) -> &str {
            &self.level
        }

        fn to_file(&self) -> bool {
            self.to_file
        }

        fn dir(&self) -> &Path {
            &self.dir
        }
    }

    #[derive(Default, Clone, PartialEq, Eq)]
    struct MountHintSignature {
        socket: Option<String>,
        runtime: Option<String>,
    }

    impl MountHintSignature {
        fn from_paths(paths: &MountHintPaths) -> Self {
            Self {
                socket: paths.socket_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                runtime: paths.runtime_dir.as_ref().map(|p| p.to_string_lossy().into_owned()),
            }
        }
    }

    struct MountHintPaths {
        socket_path: Option<PathBuf>,
        runtime_dir: Option<PathBuf>,
    }

    impl MountHintPaths {
        fn from_option(
            hints: Option<&AgentHarborFsInterposeMountHints>,
        ) -> Result<Self, InterposeError> {
            let mut socket_path = None;
            let mut runtime_dir = None;

            if let Some(hints) = hints {
                if !hints.socket_path.is_empty() {
                    socket_path = Some(path_from_bytes(&hints.socket_path)?);
                }
                if !hints.runtime_dir.is_empty() {
                    runtime_dir = Some(path_from_bytes(&hints.runtime_dir)?);
                }
            }

            Ok(Self {
                socket_path,
                runtime_dir,
            })
        }
    }

    fn state_label(state: AgentHarborFsFuseState) -> &'static str {
        match state {
            AgentHarborFsFuseState::Starting => "starting",
            AgentHarborFsFuseState::Running => "running",
            AgentHarborFsFuseState::BackingOff => "backing_off",
            AgentHarborFsFuseState::Unmounted => "unmounted",
            AgentHarborFsFuseState::Failed => "failed",
            AgentHarborFsFuseState::Unknown => "unknown",
        }
    }

    async fn supervisor_loop(
        spec: AgentHarborFsInterposeMountRequest,
        daemon_bin: PathBuf,
        runtime: Arc<InterposeRuntimePaths>,
        status: Arc<Mutex<InterposeSupervisorSnapshot>>,
        shutdown: CancellationToken,
        log_config: LogConfig,
        _session_id: String,
    ) {
        let repo_root = match path_from_bytes(&spec.repo_root) {
            Ok(path) => normalize_repo_root(&path),
            Err(err) => {
                warn!(error = %err, "invalid repo root passed to AgentHarborFS interpose manager");
                update_status(
                    &status,
                    &runtime,
                    AgentHarborFsFuseState::Failed,
                    0,
                    0,
                    Some(err.to_string()),
                )
                .await;
                cleanup_transient_paths_until_done(&runtime, &status, 0).await;
                cleanup_backstore_until_done(&runtime, &status, 0).await;
                return;
            }
        };

        let mut backoff = BACKOFF_MIN;
        let mut restart_count = 0;
        // Set when the session failed for a reason retrying cannot fix; the
        // session then ends `Failed` with it instead of `Unmounted`.
        let mut terminal_error: Option<String> = None;

        loop {
            if shutdown.is_cancelled() {
                break;
            }

            match spawn_agentharborfs_daemon(
                &daemon_bin,
                &runtime,
                &repo_root,
                spec.uid,
                spec.gid,
                &log_config,
            )
            .await
            {
                Ok(mut transport) => {
                    let pid = transport.pid;
                    runtime.persist_pid(pid);
                    let ready_deadline = Duration::from_millis(spec.mount_timeout_ms as u64);
                    match wait_for_socket(
                        &runtime.socket_path,
                        ready_deadline,
                        &shutdown,
                        runtime.owner_uid,
                        runtime.owner_gid,
                    )
                    .await
                    {
                        Ok(()) => {
                            backoff = BACKOFF_MIN;
                            update_status(
                                &status,
                                &runtime,
                                AgentHarborFsFuseState::Running,
                                pid as u64,
                                restart_count,
                                None,
                            )
                            .await;
                        }
                        Err(err) => {
                            warn!(error = %err, "agentharborfs-daemon socket not ready");
                            terminate_transport_until_done(
                                &mut transport,
                                &status,
                                &runtime,
                                restart_count,
                                "after readiness failure",
                            )
                            .await;
                            cleanup_transient_paths_until_done(&runtime, &status, restart_count)
                                .await;
                            if shutdown.is_cancelled() {
                                break;
                            }
                            restart_count += 1;
                            update_status(
                                &status,
                                &runtime,
                                AgentHarborFsFuseState::BackingOff,
                                0,
                                restart_count,
                                Some(err.to_string()),
                            )
                            .await;
                            if wait_backoff(backoff, &shutdown).await {
                                break;
                            }
                            backoff = (backoff * 2).min(BACKOFF_MAX);
                            continue;
                        }
                    }

                    let child_exit = tokio::select! {
                        result = transport.child.wait() => Some(result),
                        _ = shutdown.cancelled() => None,
                    };

                    let exit_message = child_exit.as_ref().map(|result| match result {
                        Ok(exit) => format!("agentharborfs-daemon exited: {exit}"),
                        Err(error) => format!("failed waiting on agentharborfs-daemon: {error}"),
                    });
                    let cleanup_context = if shutdown.is_cancelled() {
                        "during shutdown"
                    } else {
                        "after transport exit"
                    };
                    terminate_transport_until_done(
                        &mut transport,
                        &status,
                        &runtime,
                        restart_count,
                        cleanup_context,
                    )
                    .await;
                    cleanup_transient_paths_until_done(&runtime, &status, restart_count).await;

                    if shutdown.is_cancelled() {
                        break;
                    }

                    let exit_message = exit_message.unwrap_or_else(|| {
                        "agentharborfs-daemon stopped before shutdown was observed".to_string()
                    });
                    warn!(message = %exit_message, "agentharborfs-daemon crashed; restarting");
                    restart_count += 1;
                    update_status(
                        &status,
                        &runtime,
                        AgentHarborFsFuseState::BackingOff,
                        0,
                        restart_count,
                        Some(exit_message),
                    )
                    .await;
                    if wait_backoff(backoff, &shutdown).await {
                        break;
                    }
                    backoff = (backoff * 2).min(BACKOFF_MAX);
                }
                Err(InterposeError::HelperUnavailable(message)) => {
                    // A missing or unexecutable helper: report it at once
                    // rather than retrying it with backoff until the mount's
                    // readiness wait gives up with a blind timeout.
                    warn!(error = %message, "agentharborfs-daemon cannot be executed; failing the session");
                    update_status(
                        &status,
                        &runtime,
                        AgentHarborFsFuseState::Failed,
                        0,
                        restart_count,
                        Some(message.clone()),
                    )
                    .await;
                    terminal_error = Some(message);
                    break;
                }
                Err(err) => {
                    warn!(error = %err, "failed to spawn agentharborfs-daemon");
                    restart_count += 1;
                    update_status(
                        &status,
                        &runtime,
                        AgentHarborFsFuseState::BackingOff,
                        0,
                        restart_count,
                        Some(err.to_string()),
                    )
                    .await;
                    if wait_backoff(backoff, &shutdown).await {
                        break;
                    }
                    backoff = (backoff * 2).min(BACKOFF_MAX);
                }
            }
        }

        cleanup_transient_paths_until_done(&runtime, &status, restart_count).await;
        cleanup_backstore_until_done(&runtime, &status, restart_count).await;
        let final_state = if terminal_error.is_some() {
            AgentHarborFsFuseState::Failed
        } else {
            AgentHarborFsFuseState::Unmounted
        };
        update_status(
            &status,
            &runtime,
            final_state,
            0,
            restart_count,
            terminal_error,
        )
        .await;
        runtime.reclaim_root();
    }

    struct SupervisedInterposeChild {
        child: Child,
        process_group: ProcessGroupGuard,
        pid: u32,
    }

    async fn terminate_transport_until_done(
        transport: &mut SupervisedInterposeChild,
        status: &Arc<Mutex<InterposeSupervisorSnapshot>>,
        runtime: &Arc<InterposeRuntimePaths>,
        restart_count: u32,
        context: &str,
    ) {
        loop {
            match terminate_and_reap(
                &mut transport.child,
                &mut transport.process_group,
                TRANSPORT_TERMINATION_POLICY,
            )
            .await
            {
                Ok(()) => return,
                Err(error) => {
                    let message = format!(
                        "agentharborfs-daemon process-group cleanup remains unresolved {context}: \
                         {error}"
                    );
                    warn!(
                        error = %error,
                        process_group = transport.process_group.id(),
                        context,
                        "retrying interpose transport cleanup"
                    );
                    update_status(
                        status,
                        runtime,
                        AgentHarborFsFuseState::Failed,
                        transport.pid as u64,
                        restart_count,
                        Some(message),
                    )
                    .await;
                    sleep(CLEANUP_RETRY_DELAY).await;
                }
            }
        }
    }

    async fn cleanup_transient_paths_until_done(
        runtime: &Arc<InterposeRuntimePaths>,
        status: &Arc<Mutex<InterposeSupervisorSnapshot>>,
        restart_count: u32,
    ) {
        loop {
            let mut errors = Vec::new();
            if let Err(error) = runtime.clear_pid() {
                errors.push(format!(
                    "failed to remove interpose PID file {}: {error}",
                    runtime.pid_path.display()
                ));
            }
            if let Err(error) = runtime.clear_socket() {
                errors.push(format!(
                    "failed to remove interpose socket {}: {error}",
                    runtime.socket_path.display()
                ));
            }
            if errors.is_empty() {
                return;
            }

            let message = errors.join("; ");
            warn!(error = %message, "retrying interpose transient-path cleanup");
            update_status(
                status,
                runtime,
                AgentHarborFsFuseState::Failed,
                0,
                restart_count,
                Some(message),
            )
            .await;
            sleep(CLEANUP_RETRY_DELAY).await;
        }
    }

    async fn cleanup_backstore_until_done(
        runtime: &Arc<InterposeRuntimePaths>,
        status: &Arc<Mutex<InterposeSupervisorSnapshot>>,
        restart_count: u32,
    ) {
        let path = runtime.backstore_root.clone();
        let mut removal = spawn_backstore_removal(path.clone());
        loop {
            match timeout(BACKSTORE_CLEANUP_POLL, &mut removal).await {
                Ok(Ok(Ok(()))) => return,
                Ok(Ok(Err(error))) => {
                    let message = format!(
                        "failed to remove interpose backstore {}: {error}",
                        path.display()
                    );
                    warn!(error = %error, path = %path.display(), "retrying interpose backstore cleanup");
                    update_status(
                        status,
                        runtime,
                        AgentHarborFsFuseState::Failed,
                        0,
                        restart_count,
                        Some(message),
                    )
                    .await;
                    sleep(CLEANUP_RETRY_DELAY).await;
                    removal = spawn_backstore_removal(path.clone());
                }
                Ok(Err(join_error)) => {
                    let message = format!(
                        "interpose backstore cleanup task failed for {}: {join_error}",
                        path.display()
                    );
                    warn!(error = %join_error, path = %path.display(), "retrying interpose backstore cleanup task");
                    update_status(
                        status,
                        runtime,
                        AgentHarborFsFuseState::Failed,
                        0,
                        restart_count,
                        Some(message),
                    )
                    .await;
                    sleep(CLEANUP_RETRY_DELAY).await;
                    removal = spawn_backstore_removal(path.clone());
                }
                Err(_) => {
                    // Await the same task again. Dropping/replacing it here
                    // would detach a potentially blocked remove_dir_all and
                    // allow overlapping cleanup attempts.
                    let message = format!(
                        "interpose backstore cleanup is still pending for {}",
                        path.display()
                    );
                    update_status(
                        status,
                        runtime,
                        AgentHarborFsFuseState::Failed,
                        0,
                        restart_count,
                        Some(message),
                    )
                    .await;
                }
            }
        }
    }

    fn spawn_backstore_removal(path: PathBuf) -> JoinHandle<io::Result<()>> {
        tokio::task::spawn_blocking(move || {
            detach_branch_view(&branch_view_root_of(&path));
            remove_dir_all_if_exists(&path)
        })
    }

    /// The branch view's mount point inside a session's backstore.
    const BRANCH_VIEW_DIR: &str = "branch-view";

    fn branch_view_root_of(store: &Path) -> PathBuf {
        store.join(BRANCH_VIEW_DIR)
    }

    /// Detach a branch view a daemon that is gone left mounted (a crashed
    /// daemon cannot unmount it), so the next daemon can mount there and the
    /// store can be removed. Nothing to do when nothing is mounted.
    fn detach_branch_view(view: &Path) {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            if let Ok(target) = std::ffi::CString::new(view.as_os_str().as_bytes()) {
                unsafe { libc::umount2(target.as_ptr(), libc::MNT_DETACH) };
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = view;
    }

    async fn spawn_agentharborfs_daemon(
        binary: &Path,
        runtime: &InterposeRuntimePaths,
        repo_root: &Path,
        uid: u32,
        gid: u32,
        log_config: &LogConfig,
    ) -> Result<SupervisedInterposeChild, InterposeError> {
        // A root supervisor starts the daemon as the session user; see
        // `SessionIdentity`.
        let identity = SessionIdentity::for_spawn(uid, gid);
        let mut cmd = Command::new(binary);
        configure_owned_process(&mut cmd);
        cmd.arg(&runtime.socket_path).arg("--lower-dir").arg(repo_root);
        match runtime.branch_view_root() {
            // The session's store, served to interposed processes and, for
            // everything the shim does not reach, through the branch view
            // the sandbox binds over the workspace.
            Some(view) => {
                detach_branch_view(&view);
                // A root supervisor makes the mount point by descriptor in
                // the session user's backstore and gives it to the user (see
                // `prepare_branch_view_mount_point`); a supervisor that is
                // not root makes it with its own rights.
                #[cfg(target_os = "linux")]
                let made = match &identity {
                    Some(identity) => prepare_branch_view_mount_point(
                        &runtime.backstore_root,
                        identity.uid,
                        identity.gid,
                    ),
                    None => std::fs::create_dir_all(&view),
                };
                #[cfg(not(target_os = "linux"))]
                let made = std::fs::create_dir_all(&view);
                made.map_err(|e| {
                    InterposeError::Spawn(format!(
                        "cannot make the branch view mount point {}: {e}",
                        view.display()
                    ))
                })?;
                cmd.arg("--backstore-mode")
                    .arg("Persistent")
                    .arg("--backstore-root")
                    .arg(&runtime.backstore_root)
                    .arg("--branch-view")
                    .arg(&view);
            }
            // macOS: the same store, with no branch view (there is no FUSE
            // mount to bind; everything reaches the core through the shim).
            // A scratch `HostFs` core served interposed content from one
            // path-mirrored upper that every branch of the session shared,
            // so a write in one branch showed in its siblings and in a
            // branch made from an earlier snapshot
            // (`AgentHarborFS-Persistence.md` § The interpose transport,
            // item 6 and "Order of work" step 3;
            // issues/2026-11-26-macos-interpose-branches-leak-between-siblings-and-a-nested-ah-crashes-under-the-shim.org).
            None => {
                cmd.arg("--backstore-mode")
                    .arg("Persistent")
                    .arg("--backstore-root")
                    .arg(&runtime.backstore_root);
            }
        }
        cmd.arg("--owner-uid")
            .arg(uid.to_string())
            .arg("--owner-gid")
            .arg(gid.to_string())
            .arg("--log-level")
            .arg(log_config.level());

        if log_config.to_file() {
            // A daemon started as the session user cannot write the
            // supervisor's log directory, so its log goes to the session's
            // runtime directory, which the user owns and where the status
            // reports it (`InterposeRuntimePaths::log_path`).
            let log_dir = if identity.is_some() {
                runtime.root.as_path()
            } else {
                log_config.dir()
            };
            cmd.arg("--log-dir").arg(log_dir);
            // Pass the filename for agentharborfs-daemon
            cmd.arg("--log-file").arg("agentharborfs-daemon.log");
        }

        // For debugging, inherit stdout/stderr so we can see logs in test output
        cmd.stdout(std::process::Stdio::inherit());
        cmd.stderr(std::process::Stdio::inherit());

        if let Some(identity) = identity.clone() {
            // SAFETY: `apply` allocates nothing and calls only
            // async-signal-safe functions (setgroups, setgid, setuid), as a
            // closure that runs between fork and exec must.
            unsafe {
                cmd.pre_exec(move || identity.apply());
            }
        }

        info!(
            repo = %repo_root.display(),
            socket = %runtime.socket_path.display(),
            backstore = %runtime.backstore_root.display(),
            binary = %binary.display(),
            run_as_uid = identity.as_ref().map(|identity| identity.uid),
            run_as_gid = identity.as_ref().map(|identity| identity.gid),
            "spawning agentharborfs-daemon via supervisor",
        );

        let child = cmd.spawn().map_err(|err| {
            let message = format!("{}: {err}", binary.display());
            if is_terminal_spawn_error(&err) {
                InterposeError::HelperUnavailable(format!(
                    "cannot execute agentharborfs-daemon at {message}"
                ))
            } else {
                InterposeError::Spawn(message)
            }
        })?;
        let process_group = ProcessGroupGuard::for_child(&child).map_err(|error| {
            InterposeError::runtime(format!(
                "failed to retain spawned agentharborfs-daemon process group: {error}"
            ))
        })?;
        let pid = child.id().ok_or_else(|| {
            InterposeError::runtime("spawned agentharborfs-daemon has no process identifier")
        })?;
        Ok(SupervisedInterposeChild {
            child,
            process_group,
            pid,
        })
    }

    fn unique_backstore_dir_name() -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{SystemTime, UNIX_EPOCH};

        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let counter = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        format!("backstore-{}-{nanos}-{counter}", std::process::id())
    }

    async fn update_status(
        shared: &Arc<Mutex<InterposeSupervisorSnapshot>>,
        runtime: &Arc<InterposeRuntimePaths>,
        state: AgentHarborFsFuseState,
        pid: u64,
        restart_count: u32,
        last_error: Option<String>,
    ) {
        let mut guard = shared.lock().await;
        guard.state = state;
        guard.pid = pid;
        guard.restart_count = restart_count;
        guard.last_error = last_error.map(|s| s.into_bytes()).unwrap_or_default();
        let snapshot = guard.clone();
        drop(guard);
        runtime.persist_status(&snapshot.to_status(runtime));
    }

    fn runtime_dir_from_env() -> PathBuf {
        std::env::var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(DEFAULT_RUNTIME_DIR))
    }

    fn path_from_bytes(bytes: &[u8]) -> Result<PathBuf, InterposeError> {
        let s = String::from_utf8(bytes.to_vec())
            .map_err(|e| InterposeError::runtime(format!("invalid UTF-8 path: {e}")))?;
        Ok(PathBuf::from(s))
    }

    fn normalize_repo_root(path: &Path) -> PathBuf {
        path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
    }

    fn paths_alias(left: &Path, right: &Path) -> bool {
        comparable_path(left) == comparable_path(right)
    }

    fn comparable_path(path: &Path) -> PathBuf {
        if let Ok(canonical) = path.canonicalize() {
            return canonical;
        }

        if let (Some(parent), Some(file_name)) = (path.parent(), path.file_name()) {
            if let Ok(canonical_parent) = parent.canonicalize() {
                return canonical_parent.join(file_name);
            }
        }

        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|current| current.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    }

    fn remove_file_if_exists(path: &Path) -> io::Result<()> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn remove_dir_all_if_exists(path: &Path) -> io::Result<()> {
        match std::fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    async fn wait_for_socket(
        path: &Path,
        timeout: Duration,
        shutdown: &CancellationToken,
        uid: u32,
        gid: u32,
    ) -> Result<(), InterposeError> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if path.exists() {
                if let Err(err) = set_owner_mode(path, uid, gid, false) {
                    warn!(error = %err, path = %path.display(), "failed to adjust socket perms");
                }
                return Ok(());
            }

            if shutdown.is_cancelled() {
                return Err(InterposeError::Cancelled);
            }

            sleep(Duration::from_millis(200)).await;
        }

        Err(InterposeError::ReadyTimeout(timeout))
    }

    async fn wait_backoff(delay: Duration, shutdown: &CancellationToken) -> bool {
        tokio::select! {
            _ = shutdown.cancelled() => true,
            _ = sleep(delay) => false,
        }
    }

    fn set_owner_mode(path: &Path, uid: u32, gid: u32, is_dir: bool) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::PermissionsExt;
            let c_path = CString::new(path.as_os_str().as_bytes())?;
            unsafe {
                libc::chown(c_path.as_ptr(), uid, gid);
            }
            let mut perms = std::fs::metadata(path)?.permissions();
            perms.set_mode(if is_dir { 0o770 } else { 0o660 });
            std::fs::set_permissions(path, perms)?;
        }
        Ok(())
    }

    /// The identity a root supervisor starts a session's
    /// `agentharborfs-daemon` with: the session's uid and gid, with that gid
    /// as its only group (`specs/Sandboxing/Privileged-Daemon.md`,
    /// `MountAgentHarborFsInterpose`: "runs `agentharborfs-daemon` as the
    /// identity").
    ///
    /// The daemon opens host files for the session's interposed processes
    /// and passes them the descriptors, so the kernel must check those opens
    /// against the session's rights, not root's
    /// (`issues/2026-12-10-the-per-session-agentharborfs-daemon-runs-as-root-so-an-interposed-process-opens-host-files-with-roots-rights.org`).
    /// Those are the rights of the sandboxed workload it serves, which the
    /// sandbox drops to `setgroups([gid])` (`sandbox-core`,
    /// `process/setup_helper.rs`). The user database's other groups
    /// (`initgroups(3)`, `getgrouplist(3)`) would hand back, through the
    /// daemon, groups the sandbox dropped (`disk`, `adm`, `kvm`, ...): the
    /// reason `Privileged-Daemon.md` rejects `getgrouplist`. Not consulting
    /// the user database also keeps NSS off the root daemon's spawn path.
    ///
    /// The child calls `setgroups`, `setgid` and `setuid` in that order, each
    /// checked, before `exec`, as `privilege_drop::ChildIdentity` (task
    /// `ahsec-fsdaemon-drop-supplementary-groups`) does for the snapshots
    /// daemon's other children. Fold the two into one helper, with this group
    /// rule, once both have landed.
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct SessionIdentity {
        uid: libc::uid_t,
        gid: libc::gid_t,
        /// Always `[gid]`, built before the fork so that `apply` passes it to
        /// `setgroups(2)` without allocating in the child.
        groups: Vec<libc::gid_t>,
    }

    impl SessionIdentity {
        /// The identity to start the session's daemon with, or `None` when
        /// the supervisor is not root: it cannot change identity, and the
        /// daemon then runs as the supervisor's own user (the identity the
        /// request names was authorized against the caller upstream).
        fn for_spawn(uid: u32, gid: u32) -> Option<Self> {
            // SAFETY: geteuid(2) has no preconditions and cannot fail.
            if unsafe { libc::geteuid() } != 0 {
                return None;
            }
            Some(Self::new(uid, gid))
        }

        /// The session's uid and gid, with the gid as the only group.
        fn new(uid: u32, gid: u32) -> Self {
            Self {
                uid,
                gid,
                groups: vec![gid],
            }
        }

        /// Takes this identity. It runs in the forked child before `exec`,
        /// so it allocates nothing and makes only async-signal-safe calls.
        /// Any failure fails the spawn: the daemon never runs with an
        /// identity other than this one.
        fn apply(&self) -> io::Result<()> {
            // SAFETY: the pointer and length describe a live slice that the
            // kernel only reads; setgid(2) and setuid(2) take plain ids.
            unsafe {
                if libc::setgroups(self.groups.len() as _, self.groups.as_ptr()) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::setgid(self.gid) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::setuid(self.uid) != 0 {
                    return Err(io::Error::last_os_error());
                }
                // With the uid dropped, root must be out of reach.
                if self.uid != 0 && libc::setuid(0) == 0 {
                    return Err(io::Error::from_raw_os_error(libc::EPERM));
                }
            }
            Ok(())
        }
    }

    /// Makes the branch view's mount point, `<backstore>/branch-view`, and
    /// gives it to `uid`:`gid`, so that the daemon started as that user can
    /// mount over it (`fusermount3` wants write access to the mount point).
    ///
    /// The backstore lies in the runtime directory the session user owns, so
    /// nothing here goes by path. The backstore is opened without following
    /// a symbolic link and must be a directory owned by `uid`, as
    /// `InterposeRuntimePaths::prepare` left it. The mount point is made and
    /// opened relative to that descriptor, again without following a link,
    /// and must be a directory owned by root (just made) or by `uid` (left by
    /// an earlier daemon of the session) before root gives it away. A link
    /// planted in place of either cannot redirect root's change of owner, so
    /// root changes nothing a user owning the backstore could not change.
    #[cfg(target_os = "linux")]
    fn prepare_branch_view_mount_point(backstore: &Path, uid: u32, gid: u32) -> io::Result<()> {
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

        let store = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(backstore)?;
        let store_owner = store.metadata()?.uid();
        if store_owner != uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} belongs to uid {store_owner}, not to the session's uid {uid}",
                    backstore.display()
                ),
            ));
        }
        let name = CString::new(BRANCH_VIEW_DIR)?;
        // SAFETY: `store` is an open directory and `name` is NUL-terminated.
        if unsafe { libc::mkdirat(store.as_raw_fd(), name.as_ptr(), 0o755) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EEXIST) {
                return Err(error);
            }
        }
        // SAFETY: as above; the new descriptor is owned by `view` below.
        let raw = unsafe {
            libc::openat(
                store.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a descriptor this function just opened and owns.
        let view = unsafe { std::fs::File::from_raw_fd(raw) };
        let view_owner = view.metadata()?.uid();
        if view_owner != 0 && view_owner != uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{}/{BRANCH_VIEW_DIR} belongs to uid {view_owner}, neither root nor the session's uid {uid}",
                    backstore.display()
                ),
            ));
        }
        std::os::unix::fs::fchown(&view, Some(uid), Some(gid))?;
        view.set_permissions(std::fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use once_cell::sync::Lazy;
        use std::path::PathBuf;
        use std::time::{SystemTime, UNIX_EPOCH};
        use tempfile::tempdir;

        static GUARD: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

        fn unique_test_log(test_name: &str) -> PathBuf {
            let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .and_then(Path::parent)
                .expect("daemon crate must be nested below the workspace root");
            let log_dir = workspace.join("target/test-logs/ah-fs-snapshots-daemon");
            std::fs::create_dir_all(&log_dir).expect("create interpose manager test log directory");
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock before UNIX epoch")
                .as_nanos();
            log_dir.join(format!("{test_name}-{}-{nanos}.log", std::process::id()))
        }

        fn make_stub_daemon(dir: &Path) -> PathBuf {
            let script = dir.join("stub-agentharborfs-daemon.sh");
            let contents = r#"#!/usr/bin/env bash
set -euo pipefail
socket="$1"
lower_dir=""
backstore_mode=""
backstore_root=""
branch_view=""
shift
while [[ $# -gt 0 ]]; do
  case "$1" in
    --lower-dir)
      lower_dir="$2"
      shift 2
      ;;
    --backstore-mode)
      backstore_mode="$2"
      shift 2
      ;;
    --backstore-root)
      backstore_root="$2"
      shift 2
      ;;
    --branch-view)
      branch_view="$2"
      shift 2
      ;;
    *)
      shift
      ;;
  esac
done
if [[ "$(uname -s)" == Linux ]]; then
  if [[ "$backstore_mode" != "Persistent" || ! -d "$branch_view" ]]; then
    echo "expected --backstore-mode Persistent with a --branch-view directory, got '$backstore_mode' '$branch_view'" >&2
    exit 42
  fi
elif [[ "$backstore_mode" != "Persistent" || -n "$branch_view" ]]; then
  # macOS: a store of its own and no branch view (no FUSE mount there).
  echo "expected --backstore-mode Persistent without --branch-view, got '$backstore_mode' '$branch_view'" >&2
  exit 42
fi
if [[ -z "$backstore_root" || ! -d "$backstore_root" ]]; then
  echo "expected --backstore-root to name an existing directory, got '$backstore_root'" >&2
  exit 43
fi
if [[ -e "$lower_dir/.agentharborfs-never-ready" ]]; then
  printf '%s' "$$" > "$backstore_root/transport.pid"
  trap 'exit 0' SIGTERM SIGINT
  while true; do sleep 1; done
fi
mkdir -p "$(dirname "$socket")"
touch "$socket"
trap 'rm -f "$socket"; exit 0' SIGTERM SIGINT
while true; do sleep 1; done
"#;
            std::fs::write(&script, contents).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = std::fs::metadata(&script).unwrap().permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(&script, perms).unwrap();
            }
            script
        }

        fn sample_request(repo: &Path) -> AgentHarborFsInterposeMountRequest {
            AgentHarborFsInterposeMountRequest {
                repo_root: repo.to_string_lossy().into_owned().into_bytes(),
                uid: 0,
                gid: 0,
                mount_timeout_ms: 10_000,
            }
        }

        fn hints_for(runtime: &Path) -> AgentHarborFsInterposeMountHints {
            AgentHarborFsInterposeMountHints {
                socket_path: runtime
                    .join("agentharborfs.sock")
                    .to_string_lossy()
                    .into_owned()
                    .into_bytes(),
                runtime_dir: runtime.to_string_lossy().into_owned().into_bytes(),
            }
        }

        fn process_exists(pid: u32) -> bool {
            let Ok(pid) = libc::pid_t::try_from(pid) else {
                return false;
            };
            // SAFETY: signal zero only probes process existence.
            let result = unsafe { libc::kill(pid, 0) };
            result == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }

        fn backstore_entries(runtime: &Path) -> Vec<PathBuf> {
            let mut entries = std::fs::read_dir(runtime)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("backstore-"))
                })
                .collect::<Vec<_>>();
            entries.sort();
            entries
        }

        fn pending_transport_pid(runtime: &Path) -> Option<u32> {
            backstore_entries(runtime).into_iter().find_map(|backstore| {
                std::fs::read_to_string(backstore.join("transport.pid"))
                    .ok()?
                    .trim()
                    .parse()
                    .ok()
            })
        }

        /// Restores an environment variable when the test ends, so a test
        /// run in one process (`cargo test`) does not leak its setting.
        struct ScopedEnv {
            key: &'static str,
            old: Option<std::ffi::OsString>,
        }

        impl ScopedEnv {
            fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
                let old = std::env::var_os(key);
                std::env::set_var(key, value);
                Self { key, old }
            }

            fn remove(key: &'static str) -> Self {
                let old = std::env::var_os(key);
                std::env::remove_var(key);
                Self { key, old }
            }
        }

        impl Drop for ScopedEnv {
            fn drop(&mut self) {
                match self.old.take() {
                    Some(value) => std::env::set_var(self.key, value),
                    None => std::env::remove_var(self.key),
                }
            }
        }

        /// The interpose daemon is searched exactly like the FUSE host
        /// (`fuse_manager`'s `host_bin_candidates_*`): beside the snapshots
        /// daemon first, then a sibling `libexec/`, and never by bare name
        /// on the ambient `PATH` (FS-Snapshots-Overview.md § "How the daemon
        /// resolves its helper binaries").
        #[test]
        fn daemon_bin_candidates_search_sibling_then_libexec() {
            let _env = ScopedEnv::remove("AGENTHARBORFS_INTERPOSE_DAEMON_BIN");
            let exe_dir = PathBuf::from("/opt/agent-harbor/bin");
            let candidates = INTERPOSE_DAEMON.candidates(Some(&exe_dir));
            assert_eq!(
                candidates.first(),
                Some(&exe_dir.join("agentharborfs-daemon")),
                "the daemon's own directory must come first: {candidates:?}"
            );
            assert!(
                candidates.contains(&PathBuf::from(
                    "/opt/agent-harbor/libexec/agentharborfs-daemon"
                )),
                "libexec sibling missing: {candidates:?}"
            );
            assert!(
                candidates.contains(&PathBuf::from(
                    "/opt/agent-harbor/libexec/agent-harbor/agentharborfs-daemon"
                )),
                "libexec/agent-harbor sibling missing: {candidates:?}"
            );
            assert!(
                candidates.iter().all(|c| c.is_absolute()),
                "resolution must not fall back to a bare PATH name: {candidates:?}"
            );
        }

        #[test]
        fn daemon_bin_candidates_adds_profile_dir_for_test_binary() {
            let _env = ScopedEnv::remove("AGENTHARBORFS_INTERPOSE_DAEMON_BIN");
            let exe_dir = PathBuf::from("/work/target/debug/deps");
            let candidates = INTERPOSE_DAEMON.candidates(Some(&exe_dir));
            assert!(
                candidates.contains(&PathBuf::from("/work/target/debug/agentharborfs-daemon")),
                "profile-dir fallback missing for a deps/ test binary: {candidates:?}"
            );
        }

        #[test]
        fn daemon_bin_candidates_empty_without_exe_dir() {
            let _env = ScopedEnv::remove("AGENTHARBORFS_INTERPOSE_DAEMON_BIN");
            assert!(
                INTERPOSE_DAEMON.candidates(None).is_empty(),
                "no exe dir must mean no candidates, never a bare PATH name"
            );
        }

        /// With `agentharborfs-daemon` nowhere (no override, nothing beside
        /// the daemon or in a sibling `libexec/`, and not on `PATH` either),
        /// a mount request fails at once with the searched candidates, well
        /// under the 5 s readiness wait, and provisions nothing (issue
        /// 2026-12-01-the-fleet-snapshot-daemon-cannot-start-an-interpose-branch-...).
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn mount_fails_at_once_when_the_daemon_binary_is_absent_everywhere() {
            let _lock = GUARD.lock().await;
            let runtime_dir = tempdir().unwrap();
            let repo_dir = tempdir().unwrap();
            let prefix = tempdir().unwrap();
            let bin_dir = prefix.path().join("bin");
            std::fs::create_dir_all(&bin_dir).unwrap();
            let _runtime =
                ScopedEnv::set("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR", runtime_dir.path());
            let _bin = ScopedEnv::remove("AGENTHARBORFS_INTERPOSE_DAEMON_BIN");
            // An empty PATH: a bare-name spawn cannot find a host-installed
            // helper either, so the outcome does not depend on this machine.
            let _path = ScopedEnv::set("PATH", prefix.path());

            let manager = AgentHarborFsInterposeManager::with_helper_exe_dir(bin_dir.clone());
            let mut request = sample_request(repo_dir.path());
            request.mount_timeout_ms = 0; // the production default: 5 s
            let started = Instant::now();
            let result = manager
                .mount(
                    request,
                    Some(hints_for(runtime_dir.path())),
                    "info",
                    false,
                    Path::new("/tmp"),
                    "test-session",
                )
                .await;
            let elapsed = started.elapsed();
            let error = match result {
                Ok(status) => panic!("mount without a daemon binary succeeded: {status:?}"),
                Err(error) => error,
            };
            let message = error.to_string();
            assert!(
                elapsed < Duration::from_secs(1),
                "an unresolvable helper must fail at once, took {elapsed:?}: {message}"
            );
            assert!(
                !matches!(error, InterposeError::ReadyTimeout(_)),
                "the real cause must not surface as a readiness timeout: {message}"
            );
            for needle in [
                "agentharborfs-daemon not found".to_string(),
                "AGENTHARBORFS_INTERPOSE_DAEMON_BIN".to_string(),
                bin_dir.join("agentharborfs-daemon").display().to_string(),
                prefix.path().join("libexec/agentharborfs-daemon").display().to_string(),
            ] {
                assert!(
                    message.contains(&needle),
                    "error lacks {needle:?}: {message}"
                );
            }
            assert!(
                backstore_entries(runtime_dir.path()).is_empty(),
                "a refused mount must provision no backstore"
            );
            assert_eq!(
                AgentHarborFsFuseState::from_code(manager.status().await.state),
                AgentHarborFsFuseState::Unmounted
            );
        }

        /// A helper that resolves but cannot be executed (here its
        /// interpreter is missing, so `execve` fails with `ENOENT`) is
        /// terminal: the supervisor reports it instead of retrying the spawn
        /// with backoff until the readiness wait expires.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_daemon_binary_that_cannot_execute_fails_the_mount_at_once() {
            let _lock = GUARD.lock().await;
            let runtime_dir = tempdir().unwrap();
            let repo_dir = tempdir().unwrap();
            let stub_dir = tempdir().unwrap();
            let broken = stub_dir.path().join("agentharborfs-daemon");
            std::fs::write(&broken, "#!/nonexistent/agentharborfs-test-interpreter\n").unwrap();
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let _runtime =
                ScopedEnv::set("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR", runtime_dir.path());
            let _bin = ScopedEnv::set("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &broken);

            let manager = AgentHarborFsInterposeManager::new();
            let mut request = sample_request(repo_dir.path());
            request.mount_timeout_ms = 0;
            let started = Instant::now();
            let result = manager
                .mount(
                    request,
                    Some(hints_for(runtime_dir.path())),
                    "info",
                    false,
                    Path::new("/tmp"),
                    "test-session",
                )
                .await;
            let elapsed = started.elapsed();
            let error = match result {
                Ok(status) => panic!("mount with an unexecutable daemon succeeded: {status:?}"),
                Err(error) => error,
            };
            let message = error.to_string();
            assert!(
                elapsed < Duration::from_secs(2),
                "an unexecutable helper must fail at once, took {elapsed:?}: {message}"
            );
            assert!(
                !matches!(error, InterposeError::ReadyTimeout(_)),
                "the real cause must not surface as a readiness timeout: {message}"
            );
            assert!(
                message.contains(&broken.display().to_string()),
                "error must name the binary: {message}"
            );
            manager.unmount().await.expect("the failed session must still clean up");
        }

        /// Verifies that interpose manager can mount and unmount a stub daemon.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn mount_and_unmount_stub_daemon() {
            let _lock = GUARD.lock().await;
            let runtime_dir = tempdir().unwrap();
            let stub_dir = tempdir().unwrap();
            let repo_dir = tempdir().unwrap();

            let stub = make_stub_daemon(stub_dir.path());
            std::env::set_var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR", runtime_dir.path());
            std::env::set_var("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &stub);

            let manager = AgentHarborFsInterposeManager::new();
            let req = sample_request(repo_dir.path());
            let status = manager
                .mount(
                    req,
                    None,
                    "info",
                    false,
                    std::path::Path::new("/tmp"),
                    "test-session",
                )
                .await
                .expect("mount works");
            assert_eq!(
                AgentHarborFsFuseState::from_code(status.state),
                AgentHarborFsFuseState::Running
            );
            assert!(status.pid > 0);
            assert!(!status.socket_path.is_empty());

            manager.unmount().await.expect("unmounted");
            let status = manager.status().await;
            assert_eq!(
                AgentHarborFsFuseState::from_code(status.state),
                AgentHarborFsFuseState::Unmounted
            );
        }

        /// Verifies that mount uses the socket path from hints when provided.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn mount_respects_socket_hint() {
            let _lock = GUARD.lock().await;
            let runtime_dir = tempdir().unwrap();
            let socket_dir = tempdir().unwrap();
            let stub_dir = tempdir().unwrap();
            let repo_dir = tempdir().unwrap();

            let stub = make_stub_daemon(stub_dir.path());
            std::env::set_var("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &stub);

            let socket_path = socket_dir.path().join("agentharborfs.sock");
            let req = sample_request(repo_dir.path());
            let hints = AgentHarborFsInterposeMountHints {
                socket_path: socket_path.to_string_lossy().into_owned().into_bytes(),
                runtime_dir: runtime_dir.path().to_string_lossy().into_owned().into_bytes(),
            };

            let manager = AgentHarborFsInterposeManager::new();
            let status = manager
                .mount(
                    req,
                    Some(hints),
                    "info",
                    false,
                    std::path::Path::new("/tmp"),
                    "test-session-hints",
                )
                .await
                .expect("mount works");
            let reported_socket = PathBuf::from(String::from_utf8(status.socket_path).unwrap());
            assert_eq!(reported_socket, socket_path);
            assert!(
                reported_socket.exists(),
                "daemon should create hinted socket"
            );

            manager.unmount().await.expect("unmounted");
        }

        /// Sessions are independent: a mount for another repository, or for
        /// the same repository with another runtime directory, starts a
        /// session beside the running ones and ends none of them
        /// (`specs/CLI/snapshot.md` § `ah branch exec`, "The binding belongs
        /// to the branch": the daemon "stops when `ah branch delete` reclaims
        /// the branch";
        /// `issues/2026-11-26-the-interpose-supervisor-serves-one-session-so-a-second-interpose-branch-ends-the-first.org`).
        /// Red before: the second mount replaced the first session, whose
        /// daemon was terminated.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_second_session_leaves_the_first_running() {
            let _lock = GUARD.lock().await;
            let stub_dir = tempdir().expect("create stub directory");
            let runtimes = [
                tempdir().expect("runtime a"),
                tempdir().expect("runtime b"),
                tempdir().expect("runtime a2"),
            ];
            let repo_a = tempdir().expect("repository a");
            let repo_b = tempdir().expect("repository b");
            let stub = make_stub_daemon(stub_dir.path());
            std::env::set_var("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &stub);

            let manager = AgentHarborFsInterposeManager::new();
            let mut started = Vec::new();
            for (repo, runtime, tag) in [
                (repo_a.path(), runtimes[0].path(), "a"),
                (repo_b.path(), runtimes[1].path(), "b"),
                (repo_a.path(), runtimes[2].path(), "a2"),
            ] {
                let status = manager
                    .mount(
                        sample_request(repo),
                        Some(hints_for(runtime)),
                        "info",
                        false,
                        Path::new("/tmp"),
                        tag,
                    )
                    .await
                    .unwrap_or_else(|err| panic!("mount {tag}: {err}"));
                started.push((tag, status));
            }
            for (tag, status) in &started {
                assert!(
                    process_exists(status.pid as u32),
                    "session {tag} (pid {}) was ended by a later mount",
                    status.pid
                );
            }
            assert_eq!(manager.live_session_count().await, 3);

            // Status and unmount address one session by its socket.
            let socket_of = |tag: &str| {
                let (_, status) = started.iter().find(|(t, _)| *t == tag).unwrap();
                PathBuf::from(String::from_utf8(status.socket_path.clone()).unwrap())
            };
            assert_eq!(
                manager.status_of(&socket_of("b")).await.pid,
                started[1].1.pid,
                "status names session b"
            );
            manager.unmount_session(&socket_of("a")).await.expect("unmount session a");
            assert!(!process_exists(started[0].1.pid as u32), "session a ended");
            for (tag, status) in &started[1..] {
                assert!(
                    process_exists(status.pid as u32),
                    "session {tag} survived the unmount of session a"
                );
            }
            assert_eq!(
                AgentHarborFsFuseState::from_code(manager.status_of(&socket_of("a")).await.state),
                AgentHarborFsFuseState::Unmounted
            );
            manager
                .unmount_session(&socket_of("a"))
                .await
                .expect("unmounting a session that is gone is no error");
            assert_eq!(manager.live_session_count().await, 2);

            manager.unmount().await.expect("unmount every session");
            for (tag, status) in &started {
                assert!(
                    !process_exists(status.pid as u32),
                    "session {tag} survived the unmount of every session"
                );
            }
        }

        /// A session's runtime directory goes with it: once the session is
        /// unmounted, the directory it was given holds nothing of the
        /// supervisor's (socket, PID, status, repository record, log,
        /// backstore) and is removed; a directory that still holds someone
        /// else's file stays, with that file. Red before: the status file,
        /// the repository record and the log stayed, and so did the
        /// directory.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn an_unmounted_sessions_runtime_directory_is_reclaimed() {
            let _lock = GUARD.lock().await;
            let stub_dir = tempdir().expect("create stub directory");
            let parent = tempdir().expect("runtime parent");
            let repo = tempdir().expect("repository");
            let stub = make_stub_daemon(stub_dir.path());
            std::env::set_var("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &stub);
            let own = parent.path().join("agentharborfs-driver-own");
            let shared = parent.path().join("agentharborfs-driver-shared");
            std::fs::create_dir_all(&shared).unwrap();
            std::fs::write(shared.join("someone-else.txt"), b"keep\n").unwrap();

            let manager = AgentHarborFsInterposeManager::new();
            for (runtime, tag) in [(&own, "own"), (&shared, "shared")] {
                manager
                    .mount(
                        sample_request(repo.path()),
                        Some(hints_for(runtime)),
                        "info",
                        false,
                        Path::new("/tmp"),
                        tag,
                    )
                    .await
                    .unwrap_or_else(|err| panic!("mount {tag}: {err}"));
            }
            manager
                .unmount_session(&own.join("agentharborfs.sock"))
                .await
                .expect("unmount the own session");
            assert!(
                !own.exists(),
                "the session's runtime directory is removed: {:?}",
                std::fs::read_dir(&own).map(|d| d.flatten().map(|e| e.path()).collect::<Vec<_>>())
            );
            manager.unmount().await.expect("unmount the rest");
            let left: Vec<PathBuf> =
                std::fs::read_dir(&shared).unwrap().flatten().map(|e| e.path()).collect();
            assert_eq!(
                left,
                vec![shared.join("someone-else.txt")],
                "only the foreign file stays"
            );
        }

        /// A candidate that never becomes ready must not stop or replace the
        /// previously committed session.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn failed_replacement_preserves_current_session() {
            let _lock = GUARD.lock().await;
            let log_path = unique_test_log("failed-replacement-preserves-current-session");
            std::fs::write(&log_path, "starting failed replacement regression\n")
                .expect("create interpose replacement test log");

            let stub_dir = tempdir().expect("create stub directory");
            let first_runtime = tempdir().expect("create first runtime");
            let candidate_runtime = tempdir().expect("create candidate runtime");
            let first_repo = tempdir().expect("create first repository");
            let candidate_repo = tempdir().expect("create candidate repository");
            std::fs::write(
                candidate_repo.path().join(".agentharborfs-never-ready"),
                b"test marker",
            )
            .expect("mark never-ready candidate");

            let stub = make_stub_daemon(stub_dir.path());
            std::env::set_var("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &stub);
            let manager = AgentHarborFsInterposeManager::new();
            let first_status = manager
                .mount(
                    sample_request(first_repo.path()),
                    Some(hints_for(first_runtime.path())),
                    "info",
                    false,
                    Path::new("/tmp"),
                    "replacement-current",
                )
                .await
                .expect("mount current interpose session");

            let mut candidate_request = sample_request(candidate_repo.path());
            candidate_request.mount_timeout_ms = 400;
            let replacement = manager
                .mount(
                    candidate_request,
                    Some(hints_for(candidate_runtime.path())),
                    "info",
                    false,
                    Path::new("/tmp"),
                    "replacement-rejected",
                )
                .await;
            let status_after = manager.status().await;
            let backstores_after = backstore_entries(candidate_runtime.path());
            let diagnostics = format!(
                "first_status={first_status:?}\nreplacement={replacement:?}\n\
                 status_after={status_after:?}\ncandidate_backstores={backstores_after:?}\n"
            );
            std::fs::write(&log_path, diagnostics).expect("write failed replacement diagnostics");
            let log_size = std::fs::metadata(&log_path).expect("stat failed replacement log").len();
            let failure_context = format!("log={} size={log_size} bytes", log_path.display());

            assert!(
                replacement.is_err(),
                "never-ready replacement unexpectedly succeeded; {failure_context}"
            );
            assert_eq!(
                status_after.pid, first_status.pid,
                "replacement changed the committed PID; {failure_context}"
            );
            assert_eq!(
                AgentHarborFsFuseState::from_code(status_after.state),
                AgentHarborFsFuseState::Running,
                "current session stopped after replacement failure; {failure_context}"
            );
            assert!(
                process_exists(first_status.pid as u32),
                "current process exited after replacement failure; {failure_context}"
            );
            assert!(
                first_runtime.path().join("agentharborfs.sock").exists(),
                "current socket disappeared after replacement failure; {failure_context}"
            );
            assert!(
                backstores_after.is_empty(),
                "rejected candidate retained its backstore; {failure_context}"
            );

            manager.unmount().await.expect("unmount current session");
        }

        /// Runtime aliases must be rejected before preparation can unlink the
        /// working socket or overwrite its PID/status metadata.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn aliasing_replacement_leaves_current_runtime_untouched() {
            let _lock = GUARD.lock().await;
            let log_path = unique_test_log("aliasing-replacement-leaves-current-runtime-untouched");
            std::fs::write(&log_path, "starting aliasing replacement regression\n")
                .expect("create aliasing replacement test log");

            let stub_dir = tempdir().expect("create stub directory");
            let runtime = tempdir().expect("create shared runtime");
            let first_repo = tempdir().expect("create first repository");
            let second_repo = tempdir().expect("create second repository");
            let stub = make_stub_daemon(stub_dir.path());
            std::env::set_var("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &stub);

            let manager = AgentHarborFsInterposeManager::new();
            let hints = hints_for(runtime.path());
            let first_status = manager
                .mount(
                    sample_request(first_repo.path()),
                    Some(hints.clone()),
                    "info",
                    false,
                    Path::new("/tmp"),
                    "alias-current",
                )
                .await
                .expect("mount current interpose session");
            let replacement = manager
                .mount(
                    sample_request(second_repo.path()),
                    Some(hints),
                    "info",
                    false,
                    Path::new("/tmp"),
                    "alias-candidate",
                )
                .await;
            let status_after = manager.status().await;
            let backstores_after = backstore_entries(runtime.path());
            let diagnostics = format!(
                "first_status={first_status:?}\nreplacement={replacement:?}\n\
                 status_after={status_after:?}\nbackstores={backstores_after:?}\n"
            );
            std::fs::write(&log_path, diagnostics).expect("write aliasing replacement diagnostics");
            let log_size =
                std::fs::metadata(&log_path).expect("stat aliasing replacement log").len();
            let failure_context = format!("log={} size={log_size} bytes", log_path.display());

            let error = replacement.expect_err("aliasing replacement must fail");
            assert!(
                error.to_string().contains("aliases the active session"),
                "unexpected alias rejection: {error}; {failure_context}"
            );
            assert_eq!(
                status_after.pid, first_status.pid,
                "aliasing request changed the committed PID; {failure_context}"
            );
            assert!(
                runtime.path().join("agentharborfs.sock").exists(),
                "aliasing request unlinked the current socket; {failure_context}"
            );
            assert_eq!(
                backstores_after.len(),
                1,
                "aliasing request created or deleted a backstore; {failure_context}"
            );

            manager.unmount().await.expect("unmount current session");
        }

        /// Cancelling a replacement caller must leave both supervisors in
        /// manager-owned slots so a later unmount can reap both process trees.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn cancelled_replacement_remains_owned_until_unmount() {
            let _lock = GUARD.lock().await;
            let log_path = unique_test_log("cancelled-replacement-remains-owned-until-unmount");
            std::fs::write(&log_path, "starting cancelled replacement regression\n")
                .expect("create cancelled replacement test log");

            let stub_dir = tempdir().expect("create stub directory");
            let first_runtime = tempdir().expect("create first runtime");
            let candidate_runtime = tempdir().expect("create candidate runtime");
            let first_repo = tempdir().expect("create first repository");
            let candidate_repo = tempdir().expect("create candidate repository");
            std::fs::write(
                candidate_repo.path().join(".agentharborfs-never-ready"),
                b"test marker",
            )
            .expect("mark never-ready candidate");
            let stub = make_stub_daemon(stub_dir.path());
            std::env::set_var("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &stub);

            let manager = Arc::new(AgentHarborFsInterposeManager::new());
            let first_status = manager
                .mount(
                    sample_request(first_repo.path()),
                    Some(hints_for(first_runtime.path())),
                    "info",
                    false,
                    Path::new("/tmp"),
                    "cancel-current",
                )
                .await
                .expect("mount current interpose session");

            let task_manager = manager.clone();
            let candidate_hints = hints_for(candidate_runtime.path());
            let candidate_repo_path = candidate_repo.path().to_path_buf();
            let replacement_task = tokio::spawn(async move {
                task_manager
                    .mount(
                        sample_request(&candidate_repo_path),
                        Some(candidate_hints),
                        "info",
                        false,
                        Path::new("/tmp"),
                        "cancel-candidate",
                    )
                    .await
            });

            let deadline = Instant::now() + Duration::from_secs(3);
            let candidate_pid = loop {
                if let Some(pid) = pending_transport_pid(candidate_runtime.path()) {
                    break pid;
                }
                assert!(
                    Instant::now() < deadline,
                    "candidate did not publish its PID; log={}",
                    log_path.display()
                );
                sleep(Duration::from_millis(20)).await;
            };

            replacement_task.abort();
            let abort_result = replacement_task.await;
            manager
                .unmount()
                .await
                .expect("unmount current and cancelled candidate sessions");
            let first_live = process_exists(first_status.pid as u32);
            let candidate_live = process_exists(candidate_pid);
            let first_backstores = backstore_entries(first_runtime.path());
            let candidate_backstores = backstore_entries(candidate_runtime.path());
            let diagnostics = format!(
                "first_pid={}\ncandidate_pid={candidate_pid}\nabort_result={abort_result:?}\n\
                 first_live={first_live}\ncandidate_live={candidate_live}\n\
                 first_backstores={first_backstores:?}\n\
                 candidate_backstores={candidate_backstores:?}\n",
                first_status.pid,
            );
            std::fs::write(&log_path, diagnostics)
                .expect("write cancelled replacement diagnostics");
            let log_size =
                std::fs::metadata(&log_path).expect("stat cancelled replacement log").len();
            let failure_context = format!("log={} size={log_size} bytes", log_path.display());

            assert!(
                abort_result.is_err(),
                "replacement task was not cancelled; {failure_context}"
            );
            assert!(
                !first_live,
                "current process survived unmount; {failure_context}"
            );
            assert!(
                !candidate_live,
                "cancelled candidate process survived unmount; {failure_context}"
            );
            assert!(
                first_backstores.is_empty() && candidate_backstores.is_empty(),
                "unmount retained an interpose backstore; {failure_context}"
            );
        }

        /// A root supervisor starts each session's `agentharborfs-daemon`
        /// as the session's uid and gid, with that gid as its only group, so
        /// every host open the daemon makes for the session's processes is
        /// checked by the kernel against the session's rights: not root's,
        /// and not those of the user database's other groups, which the
        /// sandboxed workload does not hold
        /// (`specs/Sandboxing/Privileged-Daemon.md`, `MountAgentHarborFsInterpose`;
        /// `issues/2026-12-10-the-per-session-agentharborfs-daemon-runs-as-root-so-an-interposed-process-opens-host-files-with-roots-rights.org`).
        ///
        /// The stub daemon these tests start records, before it reports
        /// ready, what it can open, and the tests read its credentials from
        /// `/proc`. Red before the fix: it ran as root (`Uid: 0 0 0 0`) and
        /// opened a root-only file. Red with the user database's groups
        /// (`initgroups`): it held the session user's other groups and opened
        /// a file only one of them may read.
        ///
        /// The tests that start a daemon need a root supervisor (the test
        /// process), and a non-root user with a supplementary group in the
        /// user database. They are `#[ignore]`d in the ordinary suite and run
        /// as root by `just test-session-daemon-privilege-drop-root`. Run
        /// without root they fail: they never pass without checking. The
        /// tests of the mount point and of the identity itself run as any
        /// user.
        #[cfg(target_os = "linux")]
        mod session_user_identity {
            use super::*;
            use ah_process_output::ReliableOutput;
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            use std::os::unix::process::CommandExt;

            /// The identity the tests start a session for: a non-root user
            /// whose user-database groups include `extra_group` besides its
            /// primary group `gid`.
            struct SessionUser {
                uid: u32,
                gid: u32,
                extra_group: u32,
            }

            fn id_number(args: &[&str]) -> Option<u32> {
                let output = std::process::Command::new("id").args(args).reliable_output().ok()?;
                if !output.status.success() {
                    return None;
                }
                String::from_utf8_lossy(&output.stdout).trim().parse().ok()
            }

            /// The first non-root member of a group in `/etc/group` whose
            /// primary group is another one. Without such a user a test
            /// cannot tell the session's own gid from the user database's
            /// groups, so the test fails instead.
            fn session_user() -> SessionUser {
                let groups = std::fs::read_to_string("/etc/group").expect("read /etc/group");
                for line in groups.lines() {
                    let fields: Vec<&str> = line.split(':').collect();
                    let [_, _, group, members] = fields.as_slice() else {
                        continue;
                    };
                    let Ok(group) = group.parse::<u32>() else {
                        continue;
                    };
                    for member in members.split(',').filter(|member| !member.is_empty()) {
                        if let (Some(uid), Some(gid)) =
                            (id_number(&["-u", member]), id_number(&["-g", member]))
                        {
                            if uid != 0 && gid != group {
                                return SessionUser {
                                    uid,
                                    gid,
                                    extra_group: group,
                                };
                            }
                        }
                    }
                }
                panic!(
                    "no non-root user with a supplementary group in /etc/group \
                     (add one, for example `useradd -G adm ahfs-groups-test`)"
                );
            }

            /// Fails a test that needs a root supervisor when it runs as
            /// another user, instead of letting it pass unchecked.
            fn require_root(test: &str) {
                // SAFETY: geteuid(2) has no preconditions and cannot fail.
                let euid = unsafe { libc::geteuid() };
                assert_eq!(
                    euid, 0,
                    "{test} needs root: run `just test-session-daemon-privilege-drop-root`"
                );
            }

            fn chmod(path: &Path, mode: u32) {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                    .unwrap_or_else(|e| panic!("chmod {:o} {}: {e}", mode, path.display()));
            }

            /// A stub `agentharborfs-daemon` that, before it reports ready,
            /// tries to read each of `probes` and writes one line per probe
            /// (`open <path>: ok`, or the error) to
            /// `<backstore root>/probe-report.txt`.
            fn make_probe_stub(dir: &Path, probes: &[PathBuf]) -> PathBuf {
                let mut script = String::from(
                    r#"#!/usr/bin/env bash
set -u
socket="$1"
shift
backstore_root=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --backstore-root) backstore_root="$2"; shift 2 ;;
    *) shift ;;
  esac
done
{
  :
"#,
                );
                for probe in probes {
                    let path = probe.display();
                    script.push_str(&format!(
                        "  if err=$(cat -- '{path}' 2>&1 >/dev/null); then echo 'open {path}: ok'; \
                         else echo \"open {path}: $err\"; fi\n"
                    ));
                }
                script.push_str(
                    r#"} > "$backstore_root/probe-report.txt"
mkdir -p "$(dirname "$socket")"
touch "$socket"
trap 'rm -f "$socket"; exit 0' SIGTERM SIGINT
while true; do sleep 1; done
"#,
                );
                let stub = dir.join("agentharborfs-daemon");
                std::fs::write(&stub, script).unwrap();
                chmod(&stub, 0o755);
                stub
            }

            /// The started session's status and its stub's probe report.
            struct ProbedSession {
                manager: AgentHarborFsInterposeManager,
                status: AgentHarborFsInterposeStatusData,
                report: String,
                _dirs: Vec<tempfile::TempDir>,
            }

            /// Start a session for `user` whose daemon is the probe stub.
            /// Every directory the stub needs is traversable by `user`.
            async fn start_probed_session(
                user: &SessionUser,
                repo: tempfile::TempDir,
                probe_dirs: Vec<tempfile::TempDir>,
                probes: &[PathBuf],
                log: &Path,
            ) -> ProbedSession {
                let stub_dir = tempdir().unwrap();
                let runtime_dir = tempdir().unwrap();
                for dir in [stub_dir.path(), runtime_dir.path(), repo.path()] {
                    chmod(dir, 0o755);
                }
                let stub = make_probe_stub(stub_dir.path(), probes);
                let _bin = ScopedEnv::set("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &stub);
                let request = AgentHarborFsInterposeMountRequest {
                    repo_root: repo.path().to_string_lossy().into_owned().into_bytes(),
                    uid: user.uid,
                    gid: user.gid,
                    mount_timeout_ms: 10_000,
                };
                let manager = AgentHarborFsInterposeManager::new();
                let status = manager
                    .mount(
                        request,
                        Some(hints_for(runtime_dir.path())),
                        "info",
                        false,
                        Path::new("/tmp"),
                        "session-user-identity",
                    )
                    .await
                    .unwrap_or_else(|e| panic!("mount failed: {e}; log={}", log.display()));
                let backstore =
                    PathBuf::from(String::from_utf8_lossy(&status.backstore_root).into_owned());
                let report = std::fs::read_to_string(backstore.join("probe-report.txt"))
                    .unwrap_or_else(|e| panic!("no probe report: {e}; log={}", log.display()));
                std::fs::write(log, format!("status={status:?}\nreport:\n{report}"))
                    .expect("write the test log");
                let mut dirs = vec![stub_dir, runtime_dir, repo];
                dirs.extend(probe_dirs);
                ProbedSession {
                    manager,
                    status,
                    report,
                    _dirs: dirs,
                }
            }

            fn probe_line<'a>(report: &'a str, path: &Path) -> &'a str {
                let prefix = format!("open {}: ", path.display());
                report
                    .lines()
                    .find_map(|line| line.strip_prefix(prefix.as_str()))
                    .unwrap_or_else(|| panic!("no probe of {} in:\n{report}", path.display()))
            }

            /// One line of a `/proc/<pid>/status`, as numbers.
            fn status_ids(proc_status: &str, name: &str) -> Vec<u32> {
                proc_status
                    .lines()
                    .find_map(|line| line.strip_prefix(name))
                    .unwrap_or_else(|| panic!("no {name} in /proc status:\n{proc_status}"))
                    .split_whitespace()
                    .map(|n| n.parse().expect("numeric id"))
                    .collect()
            }

            /// (a) The daemon's real, effective, saved and filesystem uid
            /// and gid are the session's, and its only group is the session's
            /// gid: not the supervisor's groups, and not the user database's
            /// other groups of the session user.
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            #[ignore = "needs root and a user with a supplementary group: just test-session-daemon-privilege-drop-root"]
            async fn a_root_supervisor_starts_the_interpose_daemon_as_the_session_user() {
                const TEST: &str =
                    "a_root_supervisor_starts_the_interpose_daemon_as_the_session_user";
                require_root(TEST);
                let _lock = GUARD.lock().await;
                let log = unique_test_log(TEST);
                let user = session_user();
                let session =
                    start_probed_session(&user, tempdir().unwrap(), Vec::new(), &[], &log).await;

                let proc_status =
                    std::fs::read_to_string(format!("/proc/{}/status", session.status.pid))
                        .unwrap_or_else(|e| {
                            panic!("read /proc/{}/status: {e}", session.status.pid)
                        });
                let uids = status_ids(&proc_status, "Uid:");
                let gids = status_ids(&proc_status, "Gid:");
                let groups = status_ids(&proc_status, "Groups:");
                session.manager.unmount().await.expect("unmounted");

                let detail = format!(
                    "session uid={} gid={} (user-database group {} too); \
                     daemon Uid:{uids:?} Gid:{gids:?} Groups:{groups:?}; log={}",
                    user.uid,
                    user.gid,
                    user.extra_group,
                    log.display()
                );
                assert_eq!(uids, [user.uid; 4], "daemon uids: {detail}");
                assert_eq!(gids, [user.gid; 4], "daemon gids: {detail}");
                assert!(
                    !groups.contains(&user.extra_group),
                    "the daemon holds the user-database group the sandbox drops: {detail}"
                );
                assert_eq!(groups, [user.gid], "daemon groups: {detail}");
            }

            /// (b) A host file only root may read, `/etc/shadow`, and a file
            /// only a user-database group of the session user may read cannot
            /// be opened by the session's daemon: each open fails with
            /// `EACCES` ("Permission denied"), which is what `fd_open` then
            /// returns to the interposed process.
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            #[ignore = "needs root and a user with a supplementary group: just test-session-daemon-privilege-drop-root"]
            async fn the_interpose_daemon_cannot_open_a_host_file_the_session_user_cannot() {
                const TEST: &str =
                    "the_interpose_daemon_cannot_open_a_host_file_the_session_user_cannot";
                require_root(TEST);
                let _lock = GUARD.lock().await;
                let log = unique_test_log(TEST);
                let user = session_user();
                let host = tempdir().unwrap();
                chmod(host.path(), 0o755);
                let root_only = host.path().join("root-only.txt");
                std::fs::write(&root_only, b"root only\n").unwrap();
                chmod(&root_only, 0o600);
                // Readable and writable by the group only: the session user
                // holds it in the user database, the sandboxed workload not.
                let group_only = host.path().join("group-only.txt");
                std::fs::write(&group_only, b"group only\n").unwrap();
                std::os::unix::fs::chown(&group_only, Some(0), Some(user.extra_group)).unwrap();
                chmod(&group_only, 0o060);
                let mut probes = vec![root_only, group_only];
                let shadow = PathBuf::from("/etc/shadow");
                let shadow_is_private = std::fs::metadata(&shadow)
                    .is_ok_and(|meta| meta.uid() == 0 && meta.mode() & 0o004 == 0);
                if shadow_is_private {
                    probes.push(shadow);
                }
                let session =
                    start_probed_session(&user, tempdir().unwrap(), vec![host], &probes, &log)
                        .await;
                session.manager.unmount().await.expect("unmounted");

                for probe in &probes {
                    let outcome = probe_line(&session.report, probe);
                    assert!(
                        outcome.contains("Permission denied"),
                        "the daemon for uid {} opened {}: {outcome:?}; log={}",
                        user.uid,
                        probe.display(),
                        log.display()
                    );
                }
            }

            /// (c) Control: the daemon still opens what the session user may:
            /// the user's own private file in the workspace and a
            /// world-readable host file outside it.
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            #[ignore = "needs root and a user with a supplementary group: just test-session-daemon-privilege-drop-root"]
            async fn the_interpose_daemon_still_opens_what_the_session_user_may() {
                const TEST: &str = "the_interpose_daemon_still_opens_what_the_session_user_may";
                require_root(TEST);
                let _lock = GUARD.lock().await;
                let log = unique_test_log(TEST);
                let user = session_user();
                let repo = tempdir().unwrap();
                let own = repo.path().join("own.txt");
                std::fs::write(&own, b"the user's own file\n").unwrap();
                chmod(&own, 0o600);
                std::os::unix::fs::chown(&own, Some(user.uid), Some(user.gid)).unwrap();
                let host = tempdir().unwrap();
                chmod(host.path(), 0o755);
                let world_readable = host.path().join("world-readable.txt");
                std::fs::write(&world_readable, b"anyone may read this\n").unwrap();
                chmod(&world_readable, 0o644);
                let probes = vec![own, world_readable];
                let session = start_probed_session(&user, repo, vec![host], &probes, &log).await;
                session.manager.unmount().await.expect("unmounted");

                for probe in &probes {
                    assert_eq!(
                        probe_line(&session.report, probe),
                        "ok",
                        "the daemon for uid {} could not open {}; log={}",
                        user.uid,
                        probe.display(),
                        log.display()
                    );
                }
            }

            /// (d) The real `agentharborfs-daemon`, started for the session
            /// user, mounts its branch view itself, as that user, through the
            /// setuid `fusermount3`, and the session user can enter it. A
            /// host without a setuid `fusermount3` on the snapshots daemon's
            /// `PATH`, or with a `/dev/fuse` the user cannot open, cannot
            /// start a session there; this test then fails at its checks.
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            #[ignore = "needs root, the agentharborfs-daemon binary, a setuid fusermount3 and a usable /dev/fuse: just test-session-daemon-privilege-drop-root"]
            async fn the_session_daemon_mounts_its_branch_view_as_the_session_user() {
                const TEST: &str = "the_session_daemon_mounts_its_branch_view_as_the_session_user";
                require_root(TEST);
                let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .and_then(Path::parent)
                    .expect("daemon crate must be nested below the workspace root");
                let target = std::env::var_os("CARGO_TARGET_DIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| workspace.join("target"));
                let daemon = target.join("debug/agentharborfs-daemon");
                assert!(
                    daemon.is_file(),
                    "{TEST}: no {} (cargo build -p agentharborfs-daemon)",
                    daemon.display()
                );
                let fusermount = std::env::var_os("PATH")
                    .and_then(|path| {
                        std::env::split_paths(&path)
                            .map(|dir| dir.join("fusermount3"))
                            .find(|candidate| candidate.is_file())
                    })
                    .unwrap_or_else(|| panic!("{TEST}: no fusermount3 on PATH"));
                let fusermount_meta = std::fs::metadata(&fusermount).unwrap();
                assert!(
                    fusermount_meta.uid() == 0 && fusermount_meta.mode() & 0o4000 != 0,
                    "{TEST}: {} is not setuid root, and the session daemon mounts its branch view through it",
                    fusermount.display()
                );
                let fuse_mode = std::fs::metadata("/dev/fuse").expect("/dev/fuse").mode();
                assert_eq!(
                    fuse_mode & 0o006,
                    0o006,
                    "{TEST}: the session user cannot open /dev/fuse (mode {:o})",
                    fuse_mode & 0o777
                );

                let _lock = GUARD.lock().await;
                let log = unique_test_log(TEST);
                let user = session_user();
                let repo = tempdir().unwrap();
                let runtime_dir = tempdir().unwrap();
                for dir in [repo.path(), runtime_dir.path()] {
                    chmod(dir, 0o755);
                }
                std::fs::write(repo.path().join("hello.txt"), b"hello\n").unwrap();
                chmod(&repo.path().join("hello.txt"), 0o644);
                let _bin = ScopedEnv::set("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &daemon);
                let request = AgentHarborFsInterposeMountRequest {
                    repo_root: repo.path().to_string_lossy().into_owned().into_bytes(),
                    uid: user.uid,
                    gid: user.gid,
                    mount_timeout_ms: 20_000,
                };
                let manager = AgentHarborFsInterposeManager::new();
                let status = manager
                    .mount(
                        request,
                        Some(hints_for(runtime_dir.path())),
                        "info",
                        false,
                        Path::new("/tmp"),
                        TEST,
                    )
                    .await
                    .unwrap_or_else(|e| panic!("mount failed: {e}; log={}", log.display()));
                let view =
                    PathBuf::from(String::from_utf8_lossy(&status.branch_view_root).into_owned());
                let mount_line = |view: &Path| -> Option<String> {
                    let view = view.to_string_lossy();
                    std::fs::read_to_string("/proc/self/mounts")
                        .ok()?
                        .lines()
                        .find(|line| line.split_whitespace().nth(1) == Some(view.as_ref()))
                        .map(str::to_owned)
                };
                let mounted = mount_line(&view);
                let proc_status = std::fs::read_to_string(format!("/proc/{}/status", status.pid))
                    .unwrap_or_default();
                let listing = std::process::Command::new("ls")
                    .arg("-a")
                    .arg(&view)
                    .uid(user.uid)
                    .gid(user.gid)
                    .reliable_output();
                manager.unmount().await.expect("unmounted");
                let after = mount_line(&view);
                std::fs::write(
                    &log,
                    format!(
                        "status={status:?}\nmount={mounted:?}\nafter unmount={after:?}\n\
                         listing={listing:?}\nproc status:\n{proc_status}"
                    ),
                )
                .expect("write the test log");

                let mounted = mounted.unwrap_or_else(|| {
                    panic!("no mount at {}; log={}", view.display(), log.display())
                });
                let fields: Vec<&str> = mounted.split_whitespace().collect();
                assert!(
                    fields.get(2).is_some_and(|kind| kind.starts_with("fuse")),
                    "the branch view is not a FUSE mount: {mounted}"
                );
                let options = fields.get(3).copied().unwrap_or_default();
                assert!(
                    options.split(',').any(|o| o == format!("user_id={}", user.uid))
                        && options.split(',').any(|o| o == format!("group_id={}", user.gid)),
                    "the branch view was not mounted by uid {} gid {}: {mounted}; log={}",
                    user.uid,
                    user.gid,
                    log.display()
                );
                assert_eq!(
                    status_ids(&proc_status, "Uid:"),
                    [user.uid; 4],
                    "log={}",
                    log.display()
                );
                assert_eq!(
                    status_ids(&proc_status, "Groups:"),
                    [user.gid],
                    "log={}",
                    log.display()
                );
                assert!(
                    listing.as_ref().is_ok_and(|output| output.status.success()),
                    "the session user cannot enter its branch view; log={}",
                    log.display()
                );
                assert!(
                    after.is_none(),
                    "the branch view outlived the session: {after:?}"
                );
            }

            /// The identity holds the session's gid as its only group, never
            /// the user database's other groups.
            #[test]
            fn the_session_identity_holds_only_its_gid() {
                let identity = SessionIdentity::new(4_242, 4_343);
                assert_eq!((identity.uid, identity.gid), (4_242, 4_343));
                assert_eq!(identity.groups, [4_343]);
            }

            /// The identity the mount point tests give the mount point to:
            /// an unprivileged one when root runs them, else the test
            /// process's own, since only root can give a directory away.
            fn mount_point_owner() -> (u32, u32) {
                // SAFETY: geteuid(2) and getegid(2) cannot fail.
                unsafe {
                    if libc::geteuid() == 0 {
                        (65_534, 65_534)
                    } else {
                        (libc::geteuid(), libc::getegid())
                    }
                }
            }

            fn owned_dir(path: &Path, owner: (u32, u32), mode: u32) {
                std::fs::create_dir_all(path).unwrap();
                std::os::unix::fs::chown(path, Some(owner.0), Some(owner.1)).unwrap();
                chmod(path, mode);
            }

            /// The supervisor makes the mount point in the backstore and
            /// gives it to the session user, and reuses one an earlier daemon
            /// of the session left.
            #[test]
            fn the_mount_point_is_made_in_the_backstore_and_given_to_the_session_user() {
                let owner = mount_point_owner();
                let dir = tempdir().unwrap();
                let backstore = dir.path().join("backstore");
                owned_dir(&backstore, owner, 0o770);
                prepare_branch_view_mount_point(&backstore, owner.0, owner.1)
                    .expect("the mount point is made");
                prepare_branch_view_mount_point(&backstore, owner.0, owner.1)
                    .expect("an existing mount point is reused");
                let meta = std::fs::symlink_metadata(backstore.join(BRANCH_VIEW_DIR)).unwrap();
                assert!(meta.is_dir(), "the mount point is not a directory");
                assert_eq!(
                    (meta.uid(), meta.gid(), meta.mode() & 0o7777),
                    (owner.0, owner.1, 0o755)
                );
            }

            /// A symbolic link in place of the backstore is not followed: no
            /// mount point is made in, and nothing is changed at, its target.
            #[test]
            fn a_link_in_place_of_the_backstore_is_refused() {
                let owner = mount_point_owner();
                let dir = tempdir().unwrap();
                let target = dir.path().join("target");
                owned_dir(&target, owner, 0o700);
                let backstore = dir.path().join("backstore");
                std::os::unix::fs::symlink(&target, &backstore).unwrap();
                let outcome = prepare_branch_view_mount_point(&backstore, owner.0, owner.1);
                assert!(
                    outcome.is_err(),
                    "a linked backstore was followed: {outcome:?}"
                );
                assert!(
                    !target.join(BRANCH_VIEW_DIR).exists(),
                    "a mount point was made through the link"
                );
                assert_eq!(std::fs::metadata(&target).unwrap().mode() & 0o7777, 0o700);
            }

            /// A symbolic link in place of the mount point is not followed:
            /// root changes neither the owner nor the mode of its target.
            #[test]
            fn a_link_in_place_of_the_mount_point_is_refused() {
                let owner = mount_point_owner();
                // SAFETY: geteuid(2) cannot fail.
                let target_owner = if unsafe { libc::geteuid() } == 0 {
                    (0, 0)
                } else {
                    owner
                };
                let dir = tempdir().unwrap();
                let backstore = dir.path().join("backstore");
                owned_dir(&backstore, owner, 0o770);
                let target = dir.path().join("target");
                owned_dir(&target, target_owner, 0o700);
                std::os::unix::fs::symlink(&target, backstore.join(BRANCH_VIEW_DIR)).unwrap();
                let outcome = prepare_branch_view_mount_point(&backstore, owner.0, owner.1);
                assert!(
                    outcome.is_err(),
                    "a linked mount point was followed: {outcome:?}"
                );
                let meta = std::fs::metadata(&target).unwrap();
                assert_eq!(
                    (meta.uid(), meta.gid(), meta.mode() & 0o7777),
                    (target_owner.0, target_owner.1, 0o700),
                    "the link's target was changed"
                );
            }

            /// A backstore the session user does not own is refused before
            /// anything is made in it.
            #[test]
            fn a_backstore_the_session_user_does_not_own_is_refused() {
                let owner = mount_point_owner();
                let dir = tempdir().unwrap();
                // Root's own directory when root runs the test; otherwise the
                // root directory, which belongs to root.
                // SAFETY: geteuid(2) cannot fail.
                let foreign = if unsafe { libc::geteuid() } == 0 {
                    let backstore = dir.path().join("backstore");
                    owned_dir(&backstore, (0, 0), 0o755);
                    backstore
                } else {
                    PathBuf::from("/")
                };
                let outcome = prepare_branch_view_mount_point(&foreign, owner.0, owner.1);
                assert!(
                    matches!(&outcome, Err(error) if error.kind() == io::ErrorKind::PermissionDenied),
                    "a backstore owned by another uid was used: {outcome:?}"
                );
                assert!(!foreign.join(BRANCH_VIEW_DIR).exists());
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod platform {
    use std::path::Path;

    use crate::types::{
        AgentHarborFsFuseState, AgentHarborFsInterposeMountHints,
        AgentHarborFsInterposeMountRequest, AgentHarborFsInterposeStatusData,
    };

    #[derive(Debug, thiserror::Error)]
    pub enum InterposeError {
        #[error("AgentHarborFS interpose mounts are only supported on macOS and Linux")]
        Unsupported,
    }

    pub struct AgentHarborFsInterposeManager;

    impl AgentHarborFsInterposeManager {
        pub fn new() -> Self {
            Self
        }

        pub async fn mount(
            &self,
            _request: AgentHarborFsInterposeMountRequest,
            _hints: Option<AgentHarborFsInterposeMountHints>,
            _log_level: &str,
            _log_to_file: bool,
            _log_dir: &Path,
            _session_id: &str,
        ) -> Result<AgentHarborFsInterposeStatusData, InterposeError> {
            Err(InterposeError::Unsupported)
        }

        /// No supervisor can exist on unsupported platforms.
        pub async fn has_live_session(&self) -> bool {
            false
        }

        /// No supervisor can exist on unsupported platforms.
        pub async fn live_session_count(&self) -> usize {
            0
        }

        pub async fn unmount(&self) -> Result<(), InterposeError> {
            // There can be no interpose child on unsupported platforms, so
            // shutdown remains idempotent and must not make whole-daemon
            // cleanup fail.
            Ok(())
        }

        pub async fn status(&self) -> AgentHarborFsInterposeStatusData {
            AgentHarborFsInterposeStatusData {
                state: AgentHarborFsFuseState::Failed.as_code(),
                socket_path: Vec::new(),
                pid: 0,
                restart_count: 0,
                log_path: Vec::new(),
                runtime_dir: Vec::new(),
                last_error: b"AgentHarborFS interpose mounts are only supported on macOS and Linux"
                    .to_vec(),
                repo_root: Vec::new(),
                backstore_root: Vec::new(),
                branch_view_root: Vec::new(),
            }
        }
    }

    impl Default for AgentHarborFsInterposeManager {
        fn default() -> Self {
            Self::new()
        }
    }
}

#[allow(unused_imports)]
pub use platform::{AgentHarborFsInterposeManager, InterposeError};
