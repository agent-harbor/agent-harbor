// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod platform {
    use std::ffi::{CStr, CString};
    use std::io;
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use serde_json::json;
    use tokio::process::Child;
    use tokio::sync::Mutex;
    use tokio::task::JoinHandle;
    use tokio::time::{Duration, Instant, sleep, timeout};
    use tokio_util::sync::CancellationToken;
    use tracing::{debug, info, warn};

    use crate::containment::{
        self, ContainError, ContainedPath, UserRoot, make_dir_at, remove_at, write_file_at,
    };
    use crate::helper_bin::{INTERPOSE_DAEMON, is_terminal_spawn_error};
    use crate::supervisor_process::{
        OwnedSupervisor, ProcessGroupGuard, RetainedCapabilities, TRANSPORT_TERMINATION_POLICY,
        configure_owned_process, daemon_command, drop_privileges_before_exec, drops_privileges,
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
        /// A runtime directory or socket path outside the caller's per-user
        /// root, or one reached through a symlink (`containment`).
        #[error("{0}")]
        Refused(String),
    }

    impl From<ContainError> for InterposeError {
        fn from(error: ContainError) -> Self {
            match error {
                ContainError::Io { .. } => Self::Io(error.into()),
                other => Self::Refused(other.to_string()),
            }
        }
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

        /// Start (or reuse) the session for `request`. Its runtime directory
        /// and socket must lie under `user_root`, the caller's per-user root
        /// (`containment`); the supervisor acts on them only through
        /// descriptors opened beneath it.
        #[allow(clippy::too_many_arguments)]
        pub async fn mount(
            &self,
            mut request: AgentHarborFsInterposeMountRequest,
            hints: Option<AgentHarborFsInterposeMountHints>,
            user_root: UserRoot,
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
                &user_root,
                hint_paths.runtime_dir.as_deref(),
                hint_paths.socket_path.as_deref(),
            )?;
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
        /// The runtime directory, opened beneath the per-user root: every
        /// file the supervisor writes or removes there goes through it, so a
        /// symlink the caller plants in its own directory is never followed.
        root_dir: OwnedFd,
        /// The directory that holds the socket (often `root_dir` again).
        socket_dir: OwnedFd,
        socket: ContainedPath,
    }

    /// Runtime directories and the files in them stay the caller's and its
    /// group's, as before.
    const RUNTIME_DIR_MODE: libc::mode_t = 0o770;
    const RUNTIME_FILE_MODE: libc::mode_t = 0o660;
    const REPO_FILE: &CStr = c"repo.json";
    const STATUS_FILE: &CStr = c"status.json";
    const PID_FILE: &CStr = c"agentharborfs-daemon.pid";
    const LOG_FILE: &CStr = c"agentharborfs-daemon.log";
    const BRANCH_VIEW_DIR: &CStr = c"branch-view";

    struct InterposeRuntimeLayout {
        root: PathBuf,
        socket_path: PathBuf,
        runtime: ContainedPath,
        socket: ContainedPath,
    }

    impl InterposeRuntimeLayout {
        /// Resolve the session's runtime directory and socket under the
        /// caller's per-user root without creating directories, removing
        /// sockets, or rewriting metadata owned by a running session. A path
        /// outside the root (or `.`/`..` in one) is refused here.
        fn resolve(
            user_root: &UserRoot,
            runtime_hint: Option<&Path>,
            socket_hint: Option<&Path>,
        ) -> Result<Self, ContainError> {
            let default_root =
                || runtime_dir_override().unwrap_or_else(|| user_root.path().join("interpose"));
            let mut root = runtime_hint.map(PathBuf::from).unwrap_or_else(default_root);
            if root.as_os_str().is_empty() {
                root = default_root();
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
            let runtime = user_root.contain("interpose runtime directory", &root)?;
            let socket = user_root.contain("interpose socket path", &socket_path)?;
            // A socket lives in a directory of the caller's, never in the
            // per-user root itself.
            socket.parent()?;
            Ok(Self {
                root,
                socket_path,
                runtime,
                socket,
            })
        }
    }

    /// Refuse an interpose mount whose runtime directory or socket would lie
    /// outside `user_root`, or be reached through a symlink, before anything
    /// is created, chowned or unlinked (`containment`; audit of
    /// `MountAgentHarborFsInterposeWithHints { socket_path: /etc/shadow }`,
    /// which unlinked `/etc/shadow` and chowned `/etc`).
    pub fn check_hint_containment(
        user_root: &UserRoot,
        hints: Option<&AgentHarborFsInterposeMountHints>,
    ) -> Result<(), InterposeError> {
        let hint_paths = MountHintPaths::from_option(hints)?;
        let layout = InterposeRuntimeLayout::resolve(
            user_root,
            hint_paths.runtime_dir.as_deref(),
            hint_paths.socket_path.as_deref(),
        )?;
        layout.runtime.check()?;
        layout.socket.check_entry()?;
        Ok(())
    }

    impl InterposeRuntimePaths {
        fn prepare(
            repo_root: &Path,
            uid: u32,
            gid: u32,
            layout: InterposeRuntimeLayout,
        ) -> Result<Self, InterposeError> {
            let InterposeRuntimeLayout {
                root,
                socket_path,
                runtime,
                socket,
            } = layout;
            let root_dir = runtime.ensure_dir(RUNTIME_DIR_MODE)?;
            let socket_parent = socket.parent()?;
            let socket_dir = if socket_parent.path() == runtime.path() {
                root_dir.try_clone()?
            } else {
                socket_parent.ensure_dir(RUNTIME_DIR_MODE)?
            };
            let backstore_name = unique_backstore_dir_name();
            let c_backstore = CString::new(backstore_name.as_str())
                .map_err(|_| InterposeError::runtime("backstore name holds a NUL byte"))?;
            drop(make_dir_at(
                root_dir.as_fd(),
                &c_backstore,
                uid,
                gid,
                RUNTIME_DIR_MODE,
            )?);

            let runtime = Self {
                root: root.clone(),
                socket_path,
                backstore_root: root.join(&backstore_name),
                pid_path: root.join("agentharborfs-daemon.pid"),
                status_path: root.join("status.json"),
                log_path: root.join("agentharborfs-daemon.log"),
                owner_uid: uid,
                owner_gid: gid,
                root_dir,
                socket_dir,
                socket,
            };

            runtime.clear_socket()?;
            runtime.persist_repo_root(repo_root);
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

        /// Write `bytes` to `name` in the runtime directory, through its
        /// descriptor and never through a symlink (`containment::write_file_at`).
        fn write_runtime_file(&self, name: &CStr, bytes: &[u8]) -> io::Result<()> {
            write_file_at(
                self.root_dir.as_fd(),
                name,
                bytes,
                self.owner_uid,
                self.owner_gid,
                RUNTIME_FILE_MODE,
            )
        }

        fn persist_repo_root(&self, repo_root: &Path) {
            let doc = json!({
                "repo_root": repo_root.to_string_lossy(),
            });
            if let Err(err) = self.write_runtime_file(REPO_FILE, doc.to_string().as_bytes()) {
                warn!(error = %err, path = %self.root.join("repo.json").display(), "failed to persist interpose repository root");
            }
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

            if let Err(err) = self.write_runtime_file(STATUS_FILE, doc.to_string().as_bytes()) {
                warn!(error = %err, path = %self.status_path.display(), "failed to persist interpose status");
            }
        }

        fn persist_pid(&self, pid: u32) {
            if let Err(err) = self.write_runtime_file(PID_FILE, pid.to_string().as_bytes()) {
                warn!(error = %err, path = %self.pid_path.display(), "failed to persist interpose pid");
            }
        }

        fn clear_pid(&self) -> io::Result<()> {
            remove_at(self.root_dir.as_fd(), PID_FILE, false)
        }

        /// Remove what a previous daemon left at the socket path: a socket,
        /// file or symlink of the caller's (or the daemon's), never a
        /// directory and never another uid's entry.
        fn clear_socket(&self) -> io::Result<()> {
            Ok(self.socket.remove_stale_entry(self.socket_dir.as_fd())?)
        }

        /// Give the socket the daemon made to the caller, on the socket inode
        /// itself (`containment::give_socket_at`).
        ///
        /// Not when the daemon runs as the caller (a root supervisor serving
        /// another user): the socket it made is the caller's already, and
        /// the caller owns the directory, so it could have hard-linked
        /// another socket (a root-owned one) in at the name for root to give
        /// away (audit review). `give_socket_at` also refuses a socket with
        /// a second link or of a third uid.
        fn give_socket(&self) -> io::Result<()> {
            // SAFETY: geteuid has no preconditions.
            if drops_privileges(unsafe { libc::geteuid() }, self.owner_uid) {
                return Ok(());
            }
            containment::give_socket_at(
                self.socket_dir.as_fd(),
                self.socket.leaf(),
                self.owner_uid,
                self.owner_gid,
                RUNTIME_FILE_MODE,
            )
        }

        /// Open the session's backstore directory without following a
        /// symlink the caller may have put in its place.
        fn open_backstore(&self) -> io::Result<OwnedFd> {
            let name = self
                .backstore_root
                .file_name()
                .ok_or_else(|| io::Error::other("backstore path has no name"))?;
            let name = CString::new(name.as_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in path"))?;
            containment::open_beneath(
                self.root_dir.as_fd(),
                &name,
                libc::O_RDONLY | libc::O_DIRECTORY,
            )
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
            for name in [STATUS_FILE, REPO_FILE, LOG_FILE] {
                if let Err(error) = remove_at(self.root_dir.as_fd(), name, false) {
                    warn!(error = %error, path = %self.root.join(name.to_string_lossy().as_ref()).display(), "failed to remove an interpose runtime file");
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
                    match wait_for_socket(&runtime, ready_deadline, &shutdown).await {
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

    fn branch_view_root_of(store: &Path) -> PathBuf {
        store.join("branch-view")
    }

    /// Detach a branch view a daemon that is gone left mounted (a crashed
    /// daemon cannot unmount it), so the next daemon can mount there and the
    /// store can be removed. Nothing to do when nothing is mounted.
    ///
    /// The store directory sits in the caller's runtime directory, so the
    /// caller could swap it for a symlink to reach another mount named
    /// `branch-view`. The store is opened with `O_NOFOLLOW` and the view is
    /// detached through that descriptor's `/proc/self/fd` link, with
    /// `UMOUNT_NOFOLLOW` for the view itself (umount2(2)).
    fn detach_branch_view(view: &Path) {
        #[cfg(target_os = "linux")]
        {
            // Only this Linux-only path needs these; imported here so the
            // macOS build has no unused import.
            use crate::containment::open_dir_nofollow;
            use std::os::fd::AsRawFd;

            let (Some(store), Some(name)) = (view.parent(), view.file_name()) else {
                return;
            };
            let Ok(store) = open_dir_nofollow(store) else {
                return;
            };
            let target = format!("/proc/self/fd/{}/", store.as_raw_fd());
            let mut target = target.into_bytes();
            target.extend_from_slice(name.as_bytes());
            if let Ok(target) = CString::new(target) {
                // SAFETY: `target` is NUL-terminated and `store` stays open
                // until after the call.
                unsafe { libc::umount2(target.as_ptr(), libc::MNT_DETACH | libc::UMOUNT_NOFOLLOW) };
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
        let mut cmd = daemon_command(binary);
        configure_owned_process(&mut cmd);
        cmd.arg(&runtime.socket_path).arg("--lower-dir").arg(repo_root);
        match runtime.branch_view_root() {
            // The session's store, served to interposed processes and, for
            // everything the shim does not reach, through the branch view
            // the sandbox binds over the workspace.
            Some(view) => {
                detach_branch_view(&view);
                // Made in the store through its descriptor and given to the
                // caller: the daemon runs as the caller and mounts the view
                // through fusermount3, which needs a mount point it may write.
                runtime
                    .open_backstore()
                    .and_then(|store| {
                        make_dir_at(store.as_fd(), BRANCH_VIEW_DIR, uid, gid, 0o755).map(drop)
                    })
                    .map_err(|e| {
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

        // A root supervisor runs the daemon as its requester, with no
        // capability (SEC-361): as root it walked a snapshot export
        // and chowned whatever the export's symlinks named. Its branch view
        // is then mounted through fusermount3 like any user's FUSE mount.
        // SAFETY: geteuid has no preconditions.
        let dropping = drops_privileges(unsafe { libc::geteuid() }, uid);
        if dropping {
            drop_privileges_before_exec(&mut cmd, uid, gid, RetainedCapabilities::Nothing);
        }

        if log_config.to_file() {
            // A dropped daemon cannot write the supervisor's log directory;
            // its log then goes beside its socket, in its runtime directory.
            let log_dir = if dropping {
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

        info!(
            repo = %repo_root.display(),
            socket = %runtime.socket_path.display(),
            backstore = %runtime.backstore_root.display(),
            binary = %binary.display(),
            uid,
            gid,
            dropping,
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
        runtime_dir_override().unwrap_or_else(|| PathBuf::from(DEFAULT_RUNTIME_DIR))
    }

    /// The daemon's configured default runtime directory, when its
    /// environment names one. A session's runtime directory must still lie
    /// under its caller's per-user root (`InterposeRuntimeLayout::resolve`).
    fn runtime_dir_override() -> Option<PathBuf> {
        std::env::var_os("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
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

    fn remove_dir_all_if_exists(path: &Path) -> io::Result<()> {
        match std::fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    async fn wait_for_socket(
        runtime: &InterposeRuntimePaths,
        timeout: Duration,
        shutdown: &CancellationToken,
    ) -> Result<(), InterposeError> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if runtime.socket_path.exists() {
                if let Err(err) = runtime.give_socket() {
                    warn!(error = %err, path = %runtime.socket_path.display(), "failed to adjust socket perms");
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
# Who the supervisor ran this as (SEC-361: never root for a user).
id -u > "$backstore_root/spawned-uid" 2>/dev/null || true
id -G > "$backstore_root/spawned-groups" 2>/dev/null || true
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

        /// The per-user root the manager tests contain their temporary
        /// runtime directories under: the temporary directory itself, as
        /// the test process's own user.
        fn test_root() -> UserRoot {
            // SAFETY: geteuid and getegid have no preconditions.
            let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
            UserRoot::at_unchecked(&std::env::temp_dir(), uid, gid)
        }

        /// A request for the identity the tests run as. The daemon acts as
        /// the requested identity through descriptors (`fchown` of the
        /// contained runtime directory), so a non-root run can serve only
        /// itself, exactly as the dispatcher's identity rule allows.
        fn sample_request(repo: &Path) -> AgentHarborFsInterposeMountRequest {
            // SAFETY: geteuid and getegid have no preconditions.
            let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
            AgentHarborFsInterposeMountRequest {
                repo_root: repo.to_string_lossy().into_owned().into_bytes(),
                uid,
                gid,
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
                    test_root(),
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
                    test_root(),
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
        /// SEC-361: a root supervisor runs `agentharborfs-daemon` as
        /// the requester, never as root, so the daemon's own file operations
        /// (a snapshot export's ownership walk among them) carry only the
        /// requester's authority. Red before: the daemon kept root.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn contain_interpose_daemon_runs_as_its_requester() {
            assert!(
                drops_privileges(0, 65534),
                "root serving a user drops to it"
            );
            assert!(!drops_privileges(0, 0), "root serving root keeps root");
            assert!(
                !drops_privileges(65534, 65534),
                "a user daemon is already its user"
            );
        }

        /// The spawn itself: a root supervisor runs the interpose daemon as
        /// the requester, with the requester's gid as its only group (no
        /// supplementary groups from the user database). Only root can run a
        /// child as another user, so this is ignored by default and run as
        /// root with `--ignored`; run that way without root, it fails.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[ignore = "needs root: sudo -E cargo test -p ah-fs-snapshots-daemon --lib -- --ignored contain_interpose_daemon_spawn_runs_as_its_requester_with_one_group"]
        async fn contain_interpose_daemon_spawn_runs_as_its_requester_with_one_group() {
            use std::os::unix::fs::PermissionsExt;
            // SAFETY: geteuid has no preconditions.
            assert_eq!(
                unsafe { libc::geteuid() },
                0,
                "only a root supervisor can run a child as another user"
            );
            let _lock = GUARD.lock().await;
            let log = unique_test_log("contain_interpose_daemon_runs_as_its_requester");
            let base = tempdir().unwrap();
            let open = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(base.path(), open.clone()).unwrap();
            let stub_dir = base.path().join("stub");
            let repo = base.path().join("repo");
            for dir in [&stub_dir, &repo] {
                std::fs::create_dir(dir).unwrap();
                std::fs::set_permissions(dir, open.clone()).unwrap();
            }
            let stub = make_stub_daemon(&stub_dir);
            let _bin = ScopedEnv::set("AGENTHARBORFS_INTERPOSE_DAEMON_BIN", &stub);
            let runtime = base.path().join("runtime");
            const NOBODY: u32 = 65534;
            let request = AgentHarborFsInterposeMountRequest {
                repo_root: repo.to_string_lossy().into_owned().into_bytes(),
                uid: NOBODY,
                gid: NOBODY,
                mount_timeout_ms: 10_000,
            };
            let manager = AgentHarborFsInterposeManager::new();
            let mounted = manager
                .mount(
                    request,
                    Some(hints_for(&runtime)),
                    UserRoot::at_unchecked(base.path(), NOBODY, NOBODY),
                    "info",
                    false,
                    std::path::Path::new("/tmp"),
                    "contain-dropped",
                )
                .await;
            let store = backstore_entries(&runtime).first().cloned();
            let spawned = store
                .as_ref()
                .and_then(|store| std::fs::read_to_string(store.join("spawned-uid")).ok());
            let groups = store
                .as_ref()
                .and_then(|store| std::fs::read_to_string(store.join("spawned-groups")).ok());
            manager.unmount().await.expect("unmounted");
            std::fs::write(
                &log,
                format!(
                    "mount: {:?}\nspawned uid: {spawned:?}\nspawned groups: {groups:?}\n",
                    mounted.as_ref().map(|s| s.pid)
                ),
            )
            .unwrap();
            assert!(
                mounted.is_ok(),
                "mount failed: {:?}; log {}",
                mounted.err(),
                log.display()
            );
            assert_eq!(
                spawned.as_deref().map(str::trim),
                Some("65534"),
                "the daemon must run as the requester; log {}",
                log.display()
            );
            assert_eq!(
                groups.as_deref().map(str::trim),
                Some("65534"),
                "the daemon must hold only the requester's gid; log {}",
                log.display()
            );
        }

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
                    test_root(),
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
                    test_root(),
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
                        test_root(),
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
                        test_root(),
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
                    test_root(),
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
                    test_root(),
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
                    test_root(),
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
                    test_root(),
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
                    test_root(),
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
                        test_root(),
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

    /// No interpose session can start here, so no path is acted on.
    pub fn check_hint_containment(
        _user_root: &crate::containment::UserRoot,
        _hints: Option<&AgentHarborFsInterposeMountHints>,
    ) -> Result<(), InterposeError> {
        Err(InterposeError::Unsupported)
    }

    impl AgentHarborFsInterposeManager {
        pub fn new() -> Self {
            Self
        }

        #[allow(clippy::too_many_arguments)]
        pub async fn mount(
            &self,
            _request: AgentHarborFsInterposeMountRequest,
            _hints: Option<AgentHarborFsInterposeMountHints>,
            _user_root: crate::containment::UserRoot,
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
pub use platform::{AgentHarborFsInterposeManager, InterposeError, check_hint_containment};
