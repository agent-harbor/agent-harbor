// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The executor side of the hosted workspace verb
//! ([`ah_executor_control_proto::PullRpcRequest::Workspace`]).
//!
//! A hosted server never reads or writes its own disk for a tenant
//! (`specs/Hosted-Tenant-Isolation.md` §"The server's own filesystem"). The
//! workspace of a hosted session, and the `.ah/` state of a hosted task, are on
//! the organization's executor, so the server sends each operation here and
//! this module performs it against the workspace the agents actually edit.
//!
//! # Which roots, and as whom
//!
//! The server names the workspace root from its durable record of the task or
//! session, which is still what a member of the organization chose, so the
//! executor bounds it (`specs/Executor-Enrollment.md` §6.9):
//!
//! - [`WorkspaceRootPolicy`]: a root is served only inside the directories the
//!   executor serves session workspaces from, and never when it is, is inside,
//!   or contains one of the daemon's own directories (its enrollment state and
//!   SVID key, database, snapshot stores, recordings, configuration), checked
//!   as spelled and canonically. `ExecuteAgent` applies the same check to its
//!   `cwd` ([`ExecutorWorkspaceState::check_agent_cwd`]).
//! - [`IdentityMode::SessionIdentity`]: every operation runs as the identity
//!   the executor runs the session's agent as, through the `ah server
//!   workspace-op` helper ([`run_helper`]) when that is not the daemon's own,
//!   so an operation never reads or writes what the session's agent could not.
//! - Inspections run `git` hardened against the repository's configuration
//!   ([`GitInvocation::hardened_for`], `hardened_git`).
//!
//! # Confinement below the root
//!
//! Besides the root, the server names a RELATIVE path. Everything below is
//! resolved through a capability handle on the root ([`cap_std::fs::Dir`]): a
//! path, a `..` component or a symbolic link that leads outside the root fails
//! to resolve, whatever the workspace contains, with no check-then-use window.
//! On top of that:
//!
//! - every relative path passes [`validate_relative_path`] (no absolute or
//!   drive prefix, no `.`/`..`, no backslash or control character), the same
//!   lexical rule the server applies before it sends anything;
//! - a write is accepted only below `.ah/` ([`WorkspaceScope::TaskState`]),
//!   never through a link at its last component, and never creates the root;
//! - a read or a write refuses a link at its last component, and a listing
//!   reports a link as a link and never descends through it.
//!
//! Refusals answer [`PullRpcError::path_refused`]
//! ([`ah_executor_control_proto::workspace::PATH_REFUSED_CODE`]); a missing
//! path answers `not_found`.
//!
//! # Snapshots and forks
//!
//! Snapshots are taken in this executor's own AgentHarborFS snapshot service
//! (the same [`AgentHarborFsSnapshotService`] a local server runs), stored
//! under [`ExecutorWorkspaceState::snapshot_root`]. A snapshot operation names
//! the session it acts for, and a snapshot taken for another session is
//! answered as missing. The server keeps only the registry entry
//! (`fs_snapshots`, organization-scoped) that says which executor holds it. A
//! seek view or a fork is materialized beside the workspace through capability
//! handles, never through a link (`materialize`).

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use ah_executor_control_proto::workspace::{
    MAX_WORKSPACE_LIST_DEPTH, MAX_WORKSPACE_LIST_ENTRIES, MAX_WORKSPACE_READ_BYTES,
    MAX_WORKSPACE_WRITE_BYTES, validate_relative_path,
};
use ah_executor_control_proto::{
    MaterializePurpose, PullRpcError, WorkspaceEntry, WorkspaceEntryKind, WorkspaceExpectation,
    WorkspaceInspection, WorkspaceOp, WorkspaceResult, WorkspaceScope,
};
use ah_rest_server::agentharborfs_snapshots::{
    AgentHarborFsSnapshotManager, AgentHarborFsSnapshotService, CreateAgentHarborFsBranch,
    CreateAgentHarborFsSnapshot,
};
use ah_rest_server::error::ServerError;
use ah_rest_server::git_invocation::GitInvocation;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use cap_fs_ext::{DirExt as _, FollowSymlinks, OpenOptionsFollowExt as _};
use cap_std::fs::{Dir, OpenOptions};

use crate::server::session_identity::{DaemonSecret, DaemonSecretAccess, RequestOrigin};

/// The environment variable that names the directories this executor serves
/// session workspaces from: an OS path list (`:`-separated on Unix,
/// `;`-separated on Windows). When set it overrides the configuration key
/// ([`WORKSPACE_ROOTS_POINTER`]) and the defaults ([`production_policy`]); the
/// NixOS module's `workspaceRoots` option sets it for the daemon's unit.
pub const WORKSPACE_ROOTS_ENV: &str = "AH_EXECUTOR_WORKSPACE_ROOTS";

/// The configuration key that names the directories this executor serves
/// session workspaces from (`enrollment.workspace-roots`, an array of absolute
/// paths; `specs/Configuration.md`), as a JSON pointer into the merged
/// configuration. Read from the host's own configuration, never from a
/// workspace's.
pub const WORKSPACE_ROOTS_POINTER: &str = "/enrollment/workspace-roots";

/// How long one workspace operation run as the session identity may take.
/// A snapshot copies the whole workspace, so it gets longer.
const HELPER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
const HELPER_SNAPSHOT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1800);

/// The largest request the `workspace-op` helper reads from its standard input:
/// a write's base64 body plus the envelope.
const HELPER_MAX_REQUEST_BYTES: u64 = MAX_WORKSPACE_WRITE_BYTES * 2 + 1024 * 1024;

/// Which workspace roots this executor serves (`specs/Executor-Enrollment.md`
/// §6.9, "Workspace roots").
///
/// A hosted server names the root of every workspace operation, and the
/// `cwd` of every `ExecuteAgent`, from what a member of the organization chose
/// when creating the task or session. The executor is the trust boundary: a
/// root is served only when it is inside one of [`Self::roots`] (or is one),
/// and it is never one of [`Self::protected`], inside one, or a directory that
/// contains one. The protected directories are the daemon's own: its
/// enrollment state (the SVID private key), its runtime and control socket,
/// its durable database, its recordings, its configuration and its snapshot
/// stores.
///
/// Paths are compared by component, case-insensitively on Windows, both as
/// given and in their canonical spelling, so neither a link nor a different
/// spelling of the same directory gets around the check.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceRootPolicy {
    /// The directories a session workspace may be in.
    pub roots: Vec<PathBuf>,
    /// The daemon's own directories, which no workspace may be, be inside, or
    /// contain.
    pub protected: Vec<PathBuf>,
}

/// `path`, and its canonical spelling when that differs.
fn spellings(path: PathBuf) -> Vec<PathBuf> {
    let mut out = vec![dunce::simplified(&path).to_path_buf()];
    if let Ok(canonical) = dunce::canonicalize(&path) {
        if !out.contains(&canonical) {
            out.push(canonical);
        }
    }
    out
}

/// The components of `path` as compared: `.` dropped, and case-folded on
/// Windows, whose file systems are case-insensitive by default.
fn comparable_components(path: &Path) -> Vec<String> {
    dunce::simplified(path)
        .components()
        .filter(|component| !matches!(component, Component::CurDir))
        .map(|component| {
            let text = component.as_os_str().to_string_lossy();
            if cfg!(windows) {
                text.replace('/', "\\").to_lowercase()
            } else {
                text.into_owned()
            }
        })
        .collect()
}

/// Whether `path` is `ancestor` or below it.
pub(crate) fn path_is_within(path: &Path, ancestor: &Path) -> bool {
    let path = comparable_components(path);
    let ancestor = comparable_components(ancestor);
    !ancestor.is_empty() && path.len() >= ancestor.len() && path[..ancestor.len()] == ancestor[..]
}

impl WorkspaceRootPolicy {
    /// A policy serving workspaces below `roots`, never touching `protected`.
    /// Each path is kept as given and in its canonical spelling.
    pub fn new(
        roots: impl IntoIterator<Item = PathBuf>,
        protected: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        let mut policy = Self::default();
        for root in roots {
            policy.add_root(root);
        }
        for path in protected {
            policy.protect(path);
        }
        policy
    }

    /// Serve workspaces below `root` as well.
    pub fn add_root(&mut self, root: PathBuf) {
        for spelling in spellings(root) {
            if spelling.is_absolute() && !self.roots.contains(&spelling) {
                self.roots.push(spelling);
            }
        }
    }

    /// Never serve `path`, anything inside it, or anything containing it.
    pub fn protect(&mut self, path: PathBuf) {
        for spelling in spellings(path) {
            if spelling.is_absolute() && !self.protected.contains(&spelling) {
                self.protected.push(spelling);
            }
        }
    }

    /// This policy with `path` protected as well.
    #[must_use]
    pub fn protecting(mut self, path: PathBuf) -> Self {
        self.protect(path);
        self
    }

    fn protected_overlap(&self, path: &Path) -> Option<&Path> {
        self.protected
            .iter()
            .find(|protected| path_is_within(path, protected) || path_is_within(protected, path))
            .map(PathBuf::as_path)
    }

    /// Refuse `path` if it is, is inside, or contains a protected directory.
    pub fn check_not_protected(&self, path: &Path) -> Result<(), PullRpcError> {
        match self.protected_overlap(path) {
            None => Ok(()),
            Some(_) => Err(PullRpcError::path_refused(format!(
                "'{}' is, is inside, or contains one of this executor's own directories; \
                 an executor never serves one as a session workspace",
                path.display()
            ))),
        }
    }

    /// Refuse `path` unless it is inside one of the roots.
    pub fn check_within_roots(&self, path: &Path) -> Result<(), PullRpcError> {
        if self.roots.iter().any(|root| path_is_within(path, root)) {
            Ok(())
        } else {
            Err(PullRpcError::path_refused(format!(
                "'{}' is not inside a directory this executor serves session workspaces from \
                 ({WORKSPACE_ROOTS_ENV})",
                path.display()
            )))
        }
    }

    /// Refuse `root` unless it is a workspace root this executor serves.
    pub fn check(&self, root: &Path) -> Result<(), PullRpcError> {
        self.check_within_roots(root)?;
        self.check_not_protected(root)
    }

    /// Refuse the directory a seek view or a fork is materialized in unless it
    /// is inside the roots and not inside a protected directory. (It may
    /// contain one: the home a workspace lives in may hold the session's own
    /// snapshot store.)
    fn check_materialization_base(&self, base: &Path) -> Result<(), PullRpcError> {
        self.check_within_roots(base)?;
        match self.protected.iter().find(|protected| path_is_within(base, protected)) {
            None => Ok(()),
            Some(_) => Err(PullRpcError::path_refused(format!(
                "'{}' is inside one of this executor's own directories; nothing is \
                 materialized there",
                base.display()
            ))),
        }
    }

    /// Check a path the server named (an `ExecuteAgent` `cwd`, a workspace
    /// root): absolute, without `..`, and served by this policy both as
    /// spelled and, when it exists, canonically.
    pub fn check_named_path(&self, named: &str) -> Result<(), PullRpcError> {
        let path = lexical_root(named)?;
        self.check_not_protected(path)?;
        match dunce::canonicalize(path) {
            Ok(canonical) => self.check(&canonical),
            Err(_) => self.check(path),
        }
    }
}

/// Where the served directories of a [`production_policy`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServedDirectoriesSource {
    /// [`WORKSPACE_ROOTS_ENV`] (the NixOS module's `workspaceRoots`).
    Environment,
    /// The `enrollment.workspace-roots` configuration key.
    Configuration,
    /// The default: the session identity's own home.
    Default,
}

/// The directories an executor serves session workspaces from, before its
/// default agent workspace is added: [`WORKSPACE_ROOTS_ENV`] when it names
/// any absolute path; else the `enrollment.workspace-roots` key of the host's
/// configuration when it is an array (an empty one serves nothing but the
/// default agent workspace); else `identity_home`, the home of the identity
/// sessions run as ([`crate::server::in_vm_local_services::default_session_identity_home`]),
/// and never the directory holding every user's home. A relative entry is
/// ignored, with a warning.
pub fn served_directories(
    environment: Option<&std::ffi::OsStr>,
    resolved_config: &serde_json::Value,
    identity_home: Option<&Path>,
) -> (Vec<PathBuf>, ServedDirectoriesSource) {
    let absolute = |path: PathBuf, from: &str| {
        if path.is_absolute() {
            Some(path)
        } else {
            tracing::warn!(
                component = "executor-workspace",
                from,
                path = %path.display(),
                "a served workspace directory must be an absolute path; ignoring it"
            );
            None
        }
    };
    if let Some(value) = environment {
        let named: Vec<PathBuf> = std::env::split_paths(value)
            .filter(|path| !path.as_os_str().is_empty())
            .filter_map(|path| absolute(path, WORKSPACE_ROOTS_ENV))
            .collect();
        if !named.is_empty() {
            return (named, ServedDirectoriesSource::Environment);
        }
    }
    match resolved_config.pointer(WORKSPACE_ROOTS_POINTER) {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::Array(entries)) => {
            let named = entries
                .iter()
                .filter_map(|entry| match entry {
                    serde_json::Value::String(path) if !path.trim().is_empty() => {
                        absolute(PathBuf::from(path), "enrollment.workspace-roots")
                    }
                    other => {
                        tracing::warn!(
                            component = "executor-workspace",
                            value = %other,
                            "enrollment.workspace-roots entries are non-empty path strings; \
                             ignoring one"
                        );
                        None
                    }
                })
                .collect();
            return (named, ServedDirectoriesSource::Configuration);
        }
        Some(other) => tracing::warn!(
            component = "executor-workspace",
            value = %other,
            "enrollment.workspace-roots is an array of absolute paths; ignoring it and \
             serving the default"
        ),
    }
    (
        identity_home.map(Path::to_path_buf).into_iter().collect(),
        ServedDirectoriesSource::Default,
    )
}

/// The host's own configuration layers (system, user, environment), from which
/// an executor reads `enrollment.workspace-roots` and the guest-session
/// runtime's keys (`enrollment.session-runtime`, `[enrollment.guest]`).
///
/// Never a workspace's or a repository's: the daemon is shared by every
/// session it serves, so the directory it happened to be started in (whose
/// workspace file [`crate::config::load_config`] would merge) must not decide
/// which directories it serves or where its sessions run (Batch K2c-2; the
/// review of K2c-1 found both keys readable from a workspace file). A
/// configuration that cannot be loaded reads as empty, with an error logged,
/// so every key takes its default.
pub fn host_configuration() -> serde_json::Value {
    match crate::config::load_host_config() {
        Ok(config) => config.resolved_json,
        Err(error) => {
            tracing::error!(
                component = "executor-workspace",
                error = %format!("{error:#}"),
                "could not load the host configuration; enrollment.workspace-roots, the \
                 guest-session runtime's keys and network.quic-handshake-timeout read as unset"
            );
            serde_json::Value::Null
        }
    }
}

/// The policy an enrollment daemon serves hosted workspaces under
/// (`specs/Executor-Enrollment.md` §6.9, "Workspace roots").
///
/// Roots: [`served_directories`] (the override variable, the
/// `enrollment.workspace-roots` key, else the session identity's own home:
/// the `drop-privs-exec` target's home on Unix, the user's home for a user's
/// own daemon, whose sessions run as that user, none for a service daemon
/// whose sessions' identities are resolved per session), plus `default_cwd`,
/// the daemon's default agent workspace.
///
/// Protected: the enrollment state directory and the control socket's
/// directory (the SVID private key and `enrollments.toml` live there), the
/// durable database's directory (and with it the daemon's snapshot store), the
/// recordings directories, the configuration files, and the daemon's own home
/// unless it is a user's own daemon. A user's own daemon's home is never
/// protected as a whole (its files are), so the workspaces in it stay
/// servable.
pub fn production_policy(default_cwd: Option<&Path>) -> WorkspaceRootPolicy {
    let mut policy = WorkspaceRootPolicy::default();
    let resolved_config = host_configuration();
    let (identity_home, sessions_run_as_another_identity) =
        crate::server::in_vm_local_services::default_session_identity_home();
    let environment = std::env::var_os(WORKSPACE_ROOTS_ENV);
    let (served, source) = served_directories(
        environment.as_deref(),
        &resolved_config,
        identity_home.as_deref(),
    );
    for root in served {
        policy.add_root(root);
    }
    if let Some(cwd) = default_cwd {
        policy.add_root(cwd.to_path_buf());
    }
    let home = dirs::home_dir();
    let mut protect_dir_of = |file: &Path| {
        policy.protect(file.to_path_buf());
        if let Some(parent) = file.parent().filter(|parent| parent.parent().is_some()) {
            let is_home = home
                .as_deref()
                .is_some_and(|home| comparable_components(home) == comparable_components(parent));
            if !is_home || sessions_run_as_another_identity {
                policy.protect(parent.to_path_buf());
            }
        }
    };
    // The enrollment state directory where the host's configuration puts it
    // (`[enrollment] state-dir`) and where the default puts it. The directory
    // a daemon was started with (`--state-dir`) is added when it starts
    // ([`ExecutorWorkspaceState::protect_enrollment_paths`]).
    for paths in [
        crate::enroll::paths::EnrollmentPaths::resolve_for_host(&resolved_config, None, None),
        crate::enroll::paths::EnrollmentPaths::resolve(None, None),
    ]
    .into_iter()
    .flatten()
    {
        protect_dir_of(&paths.registry_path());
        protect_dir_of(&paths.control_socket);
    }
    protect_dir_of(&ah_server::recorder::default_daemon_db_path());
    let system_config = config_core::paths::system_config_path();
    protect_dir_of(&config_core::paths::resolve_user_config_path(
        &system_config,
    ));
    protect_dir_of(&system_config);
    policy.protect(PathBuf::from("/var/lib/ah/recordings"));
    policy.protect(std::env::temp_dir().join("ah-recordings"));
    if sessions_run_as_another_identity {
        if let Some(home) = home {
            policy.protect(home);
        }
    }
    if policy.roots.is_empty() {
        tracing::warn!(
            component = "executor-workspace",
            ?source,
            "this executor serves no session workspace directory: every hosted workspace \
             root and agent cwd is refused until `enrollment.workspace-roots` (or \
             {WORKSPACE_ROOTS_ENV}) names one"
        );
    } else {
        tracing::info!(
            component = "executor-workspace",
            ?source,
            roots = ?policy.roots,
            "hosted session workspaces are served from these directories"
        );
    }
    policy
}

/// How the executor runs a workspace operation, relative to the identity the
/// session's agent runs as.
#[derive(Debug, Clone, Default)]
pub enum IdentityMode {
    /// Run as the identity this executor runs the session's agent as
    /// (production): through the `ah server workspace-op` helper wrapped in
    /// `drop-privs-exec` (Unix) or `run-as-user` (Windows) when the agent runs
    /// as another identity, in this process when the agent runs as the
    /// daemon's own ([`crate::server::in_vm_local_services`]).
    #[default]
    SessionIdentity,
    /// Always in this process (the helper itself).
    InProcess,
    /// Always through this helper command, with no identity switch: the
    /// helper path, testable without a second account.
    Helper {
        /// The `ah` program.
        program: PathBuf,
    },
}

/// The per-executor state the workspace verb keeps: which roots it serves,
/// how it runs an operation as the session identity, the per-file write locks
/// that make a compare-and-set atomic, and the executor's snapshot service.
#[derive(Default)]
pub struct ExecutorWorkspaceState {
    /// Where this executor's AgentHarborFS snapshot service stores snapshots
    /// when it runs an operation in its own process. `None` uses
    /// [`default_snapshot_root`].
    snapshot_root: Option<PathBuf>,
    /// The roots this executor serves. `None`: this executor serves no hosted
    /// workspace, and the workspace verb refuses every root.
    policy: StdMutex<Option<WorkspaceRootPolicy>>,
    identity: IdentityMode,
    /// The daemon's secrets: a configured session account that can read one
    /// (or connect to one that is a socket) is refused
    /// ([`crate::server::session_identity::refuse_daemon_equivalent_account`]).
    secrets: StdMutex<Vec<DaemonSecret>>,
    locks: StdMutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
    /// Snapshot operations are serialized: run as the session identity, each
    /// is a separate process opening the same store.
    snapshot_lock: tokio::sync::Mutex<()>,
    snapshots: StdMutex<Option<Arc<AgentHarborFsSnapshotService>>>,
    /// Where this executor's recorder keeps each session's recording
    /// (`<root>/<session>/events.ahr`). `None` looks where the recorder writes
    /// by default ([`default_recording_roots`]).
    recordings_root: Option<PathBuf>,
}

impl std::fmt::Debug for ExecutorWorkspaceState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecutorWorkspaceState")
            .field("snapshot_root", &self.snapshot_root)
            .field("policy", &self.policy())
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

/// Where the executor's recorder keeps session recordings by default, in the
/// order it tries them (`in_vm_local_services::pick_recordings_dir`): the
/// system recordings directory, else the temporary directory's.
pub fn default_recording_roots() -> Vec<PathBuf> {
    if let Some(root) = crate::server::in_vm_local_services::recordings_root_override() {
        return vec![root.to_path_buf()];
    }
    vec![
        PathBuf::from("/var/lib/ah/recordings"),
        std::env::temp_dir().join("ah-recordings"),
    ]
}

/// The most text of a recorded conversation one
/// [`WorkspaceOp::SessionConversation`] answers; older turns beyond it are
/// left out (and the answer says so), the newest kept.
pub const MAX_SESSION_CONVERSATION_BYTES: usize = 1024 * 1024;

/// The snapshot store an executor uses when none is configured: below the
/// platform's local data directory of the identity it runs as, or the
/// temporary directory when there is none.
pub fn default_snapshot_root() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("agent-harbor")
        .join("executor-workspace-snapshots")
}

impl ExecutorWorkspaceState {
    /// State serving the workspace roots `policy` allows, as the session
    /// identity.
    pub fn new(policy: WorkspaceRootPolicy) -> Self {
        Self {
            policy: StdMutex::new(Some(policy)),
            ..Self::default()
        }
    }

    /// Protect `path` as well (an enrollment's identity directory, learned
    /// when it connects). No effect when this executor serves no hosted
    /// workspace.
    pub fn protect(&self, path: PathBuf) {
        let mut policy = self.policy.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(policy) = policy.as_mut() {
            policy.protect(path);
        }
    }

    /// Record one of the daemon's secrets (an enrollment's identity key, its
    /// bootstrap handoff, the enrollment registry, the control socket). Its
    /// path is protected as well.
    pub fn register_secret(&self, path: PathBuf, access: DaemonSecretAccess) {
        self.protect(path.clone());
        let mut secrets = self.secrets.lock().unwrap_or_else(|poison| poison.into_inner());
        let secret = DaemonSecret { path, access };
        if !secrets.contains(&secret) {
            secrets.push(secret);
        }
    }

    /// Protect the enrollment paths this daemon actually runs with (its
    /// `--state-dir` and control socket, which may differ from the
    /// configured and default ones [`production_policy`] knows), and record
    /// its enrollment registry and control socket as secrets.
    pub fn protect_enrollment_paths(&self, paths: &crate::enroll::paths::EnrollmentPaths) {
        self.protect(paths.state_dir.clone());
        if let Some(dir) = paths.control_socket.parent().filter(|dir| dir.parent().is_some()) {
            self.protect(dir.to_path_buf());
        }
        self.register_secret(paths.registry_path(), DaemonSecretAccess::Read);
        self.register_secret(paths.control_socket.clone(), DaemonSecretAccess::Connect);
    }

    /// The daemon's secrets recorded so far ([`Self::register_secret`]).
    pub fn daemon_secrets(&self) -> Vec<DaemonSecret> {
        self.secrets.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
    }

    /// This state, with in-process snapshots stored below `snapshot_root`.
    #[must_use]
    pub fn with_snapshot_root(mut self, snapshot_root: PathBuf) -> Self {
        self.snapshot_root = Some(snapshot_root);
        self
    }

    /// This state, running operations as `identity` says.
    #[must_use]
    pub fn with_identity(mut self, identity: IdentityMode) -> Self {
        self.identity = identity;
        self
    }

    /// This state, reading session recordings below `recordings_root`
    /// (`<root>/<session>/events.ahr`).
    #[must_use]
    pub fn with_recordings_root(mut self, recordings_root: PathBuf) -> Self {
        self.recordings_root = Some(recordings_root);
        self
    }

    /// The recording this executor's recorder wrote for `session_id`, if
    /// there is one. Located by the session id alone (a safe path component),
    /// never by a path a request names.
    fn session_recording(&self, session_id: &str) -> Result<Option<PathBuf>, PullRpcError> {
        let session = safe_component("session", session_id)?;
        let roots = match self.recordings_root.as_ref() {
            Some(root) => vec![root.clone()],
            None => default_recording_roots(),
        };
        Ok(roots
            .into_iter()
            .map(|root| root.join(&session).join("events.ahr"))
            .find(|path| {
                std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
            }))
    }

    /// The directory this executor's in-process snapshots are stored below.
    pub fn snapshot_root(&self) -> PathBuf {
        self.snapshot_root.clone().unwrap_or_else(default_snapshot_root)
    }

    /// The policy in force, with this state's own snapshot store protected;
    /// `None` when this executor serves no hosted workspace.
    pub fn policy(&self) -> Option<WorkspaceRootPolicy> {
        self.policy
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
            .map(|policy| policy.protecting(self.snapshot_root()))
    }

    /// Check the `cwd` an `ExecuteAgent` names. An executor that serves no
    /// hosted workspace (no policy) does not check it; one that does applies
    /// the same rule as to a workspace root, so an agent never starts in, and
    /// the daemon never prepares, one of the daemon's own directories.
    pub fn check_agent_cwd(&self, cwd: &str) -> Result<(), PullRpcError> {
        match self.policy() {
            None => Ok(()),
            Some(policy) => policy.check_named_path(cwd),
        }
    }

    fn lock_for(&self, key: PathBuf) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(|poison| poison.into_inner());
        Arc::clone(locks.entry(key).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))))
    }

    fn snapshot_service(&self) -> Result<Arc<AgentHarborFsSnapshotService>, PullRpcError> {
        let mut slot = self.snapshots.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(service) = slot.as_ref() {
            return Ok(Arc::clone(service));
        }
        let root = self.snapshot_root();
        let service = Arc::new(
            AgentHarborFsSnapshotService::new_with_storage_root(root.clone()).map_err(|err| {
                PullRpcError::internal(format!(
                    "this executor's snapshot store at '{}' cannot be opened: {}",
                    root.display(),
                    server_error_detail(&err)
                ))
            })?,
        );
        *slot = Some(Arc::clone(&service));
        Ok(service)
    }
}

/// One workspace operation handed to the `ah server workspace-op` helper on
/// its standard input.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceOpRequest {
    /// The session the operation acts for.
    pub session_id: String,
    /// The workspace root the server named.
    pub root: String,
    /// The operation.
    pub op: WorkspaceOp,
    /// The daemon's policy; the helper re-checks the root against it as the
    /// session identity.
    pub policy: WorkspaceRootPolicy,
    /// Where the helper stores snapshots; `None` is the session identity's own
    /// [`default_snapshot_root`].
    pub snapshot_root: Option<PathBuf>,
}

/// The helper's answer on its standard output.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceOpReply {
    /// The operation's result.
    Ok(WorkspaceResult),
    /// The operation's refusal or failure.
    Err(PullRpcError),
}

/// `ah server workspace-op`: perform the one operation on standard input, as
/// whatever identity this process runs as, and answer on standard output.
/// Invoked by the executor daemon through `drop-privs-exec` / `run-as-user`
/// so a tenant's workspace operation never runs with the daemon's privilege.
pub async fn run_helper() -> anyhow::Result<()> {
    let mut input = Vec::new();
    std::io::stdin().take(HELPER_MAX_REQUEST_BYTES + 1).read_to_end(&mut input)?;
    let reply = if input.len() as u64 > HELPER_MAX_REQUEST_BYTES {
        WorkspaceOpReply::Err(PullRpcError::too_large(
            "the workspace operation is over the helper's request limit",
        ))
    } else {
        match serde_json::from_slice::<WorkspaceOpRequest>(&input) {
            Err(err) => WorkspaceOpReply::Err(PullRpcError::bad_request(format!(
                "the workspace operation request is not valid: {err}"
            ))),
            Ok(request) => {
                let mut state = ExecutorWorkspaceState::new(request.policy)
                    .with_identity(IdentityMode::InProcess);
                state.snapshot_root = request.snapshot_root;
                // The helper's own store is protected too (`policy()`).
                match perform(&state, &request.session_id, &request.root, request.op).await {
                    Ok(result) => WorkspaceOpReply::Ok(result),
                    Err(err) => WorkspaceOpReply::Err(err),
                }
            }
        }
    };
    crate::rest_cli::write_stdout_line(serde_json::to_string(&reply)?)
}

/// `ah server workspace-op` (hidden): the helper [`run_helper`] runs.
#[derive(Debug, Clone, clap::Args)]
pub struct WorkspaceOpArgs {}

impl WorkspaceOpArgs {
    /// Perform the operation on standard input.
    pub async fn run(self) -> anyhow::Result<()> {
        run_helper().await
    }
}

/// Serve one hosted workspace operation on the workspace of `session_id` at
/// `root`, for a request from the remote server.
pub async fn serve(
    state: &ExecutorWorkspaceState,
    session_id: &str,
    root: &str,
    op: WorkspaceOp,
) -> Result<WorkspaceResult, PullRpcError> {
    serve_from(state, &RequestOrigin::default(), session_id, root, op).await
}

/// [`serve`], for a request from `origin` (which selects the identity the
/// session runs as, as for `ExecuteAgent`).
pub async fn serve_from(
    state: &ExecutorWorkspaceState,
    origin: &RequestOrigin,
    session_id: &str,
    root: &str,
    op: WorkspaceOp,
) -> Result<WorkspaceResult, PullRpcError> {
    let operation = op.name();
    tracing::debug!(
        component = "executor-workspace",
        session_id,
        operation,
        "serving a hosted workspace operation"
    );
    let policy = state.policy().ok_or_else(|| {
        PullRpcError::path_refused(
            "this executor serves no hosted workspace roots; a workspace operation is refused",
        )
    })?;
    // Before anything runs, and before the session identity is resolved from
    // the workspace's configuration: the root must be absolute, free of `..`,
    // and, as spelled and canonically, a root this executor serves. (A
    // snapshot's manifest and blobs do not need the workspace to still exist:
    // for them only the spelling is checked.) The check is repeated where the
    // operation runs, as the session identity, so a link swapped in between
    // gains nothing.
    let lexical = lexical_root(root)?;
    if reads_only_the_snapshot_store(&op) {
        policy.check_not_protected(lexical)?;
    } else {
        policy.check_named_path(root)?;
    }
    // The executor's own recording of the session's run is the daemon's,
    // in one of its protected directories: it is read here, by the daemon,
    // from the session id alone, and no helper (nor path the request names) is
    // involved.
    if matches!(op, WorkspaceOp::SessionConversation {}) {
        let recording = state.session_recording(session_id)?;
        return run_blocking(move || session_conversation(recording.as_deref())).await;
    }
    // The daemon serializes what must be atomic across every operation it
    // serves, whichever process performs it. Keyed by the root's canonical
    // spelling, so two records that spell the same workspace differently
    // (another case on Windows, a link) share one lock.
    let lock_root = dunce::canonicalize(lexical).unwrap_or_else(|_| lexical.to_path_buf());
    let lock_key = match &op {
        WorkspaceOp::Write { path, .. } | WorkspaceOp::Remove { path, .. } => {
            Some(lock_root.join(path))
        }
        WorkspaceOp::AppendMilestoneEntry { .. } => Some(lock_root.join(".milestones")),
        _ => None,
    };
    let write_lock = lock_key.map(|key| state.lock_for(key));
    let _write_guard = match write_lock.as_ref() {
        Some(lock) => Some(lock.lock().await),
        None => None,
    };
    let snapshot_op = matches!(
        op,
        WorkspaceOp::SnapshotCreate { .. }
            | WorkspaceOp::SnapshotManifest { .. }
            | WorkspaceOp::SnapshotBlob { .. }
            | WorkspaceOp::SnapshotMaterialize { .. }
            | WorkspaceOp::SnapshotDiff { .. }
            | WorkspaceOp::SnapshotDelete { .. }
            | WorkspaceOp::ForkDiscard { .. }
    );
    let _snapshot_guard = if snapshot_op {
        Some(state.snapshot_lock.lock().await)
    } else {
        None
    };
    let helper = match &state.identity {
        IdentityMode::InProcess => None,
        IdentityMode::Helper { program } => Some((
            program.display().to_string(),
            helper_child_args(),
            state.snapshot_root.clone(),
        )),
        IdentityMode::SessionIdentity => {
            let mut child = vec![
                crate::server::in_vm_local_services::internal_helper_program()
                    .display()
                    .to_string(),
            ];
            child.extend(helper_child_args());
            crate::server::in_vm_local_services::as_session_identity(
                lexical,
                origin,
                &state.daemon_secrets(),
                child,
            )?
            .map(|(program, args)| (program, args, None))
        }
    };
    match helper {
        None => perform(state, session_id, root, op).await,
        Some((program, args, snapshot_root)) => {
            let request = WorkspaceOpRequest {
                session_id: session_id.to_string(),
                root: root.to_string(),
                op,
                policy,
                snapshot_root,
            };
            let timeout = if snapshot_op {
                HELPER_SNAPSHOT_TIMEOUT
            } else {
                HELPER_TIMEOUT
            };
            run_through_helper(&program, &args, &request, timeout).await
        }
    }
}

/// The arguments after the `ah` program that run the helper.
fn helper_child_args() -> Vec<String> {
    vec![
        "--log-file".to_string(),
        crate::server::in_vm_local_services::internal_helper_log_file().to_string(),
        "server".to_string(),
        "workspace-op".to_string(),
    ]
}

async fn run_through_helper(
    program: &str,
    args: &[String],
    request: &WorkspaceOpRequest,
    timeout: std::time::Duration,
) -> Result<WorkspaceResult, PullRpcError> {
    use tokio::io::AsyncWriteExt as _;
    let body = serde_json::to_vec(request).map_err(|err| {
        PullRpcError::internal(format!(
            "encode the workspace operation for its helper: {err}"
        ))
    })?;
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|err| {
        PullRpcError::internal(format!(
            "start the workspace operation helper '{program}': {err}"
        ))
    })?;
    let mut stdin = child.stdin.take().ok_or_else(|| {
        PullRpcError::internal("the workspace operation helper has no standard input")
    })?;
    let run = async move {
        stdin.write_all(&body).await?;
        stdin.shutdown().await?;
        drop(stdin);
        child.wait_with_output().await
    };
    let output = tokio::time::timeout(timeout, run)
        .await
        .map_err(|_| {
            PullRpcError::internal(format!(
                "the workspace operation helper did not answer within {}s",
                timeout.as_secs()
            ))
        })?
        .map_err(|err| {
            PullRpcError::internal(format!("run the workspace operation helper: {err}"))
        })?;
    let reply = String::from_utf8_lossy(&output.stdout);
    let reply = reply.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or_default();
    match serde_json::from_str::<WorkspaceOpReply>(reply) {
        Ok(WorkspaceOpReply::Ok(result)) => Ok(result),
        Ok(WorkspaceOpReply::Err(err)) => Err(err),
        Err(err) => Err(PullRpcError::internal(format!(
            "the workspace operation helper exited with {} and no answer ({err}); stderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))),
    }
}

/// Perform one operation in this process, as whatever identity it runs as.
async fn perform(
    state: &ExecutorWorkspaceState,
    session_id: &str,
    root: &str,
    op: WorkspaceOp,
) -> Result<WorkspaceResult, PullRpcError> {
    let policy = state.policy().ok_or_else(|| {
        PullRpcError::path_refused("this executor serves no hosted workspace roots")
    })?;
    // A snapshot's manifest and blobs live in the snapshot store, not in the
    // workspace, so reading them does not need the workspace to still exist;
    // every other operation checks the root as named (a missing root outside
    // the served roots is refused, not reported missing), resolves it, and
    // checks the canonical root it resolved to.
    let canonical_root = match &op {
        op if reads_only_the_snapshot_store(op) => {
            policy.check_not_protected(lexical_root(root)?)?;
            PathBuf::new()
        }
        _ => {
            policy.check_named_path(root)?;
            let canonical = resolve_root(root)?;
            policy.check(&canonical)?;
            canonical
        }
    };
    match op {
        WorkspaceOp::Stat { scope, path } => {
            run_blocking(move || stat(&canonical_root, scope, &path)).await
        }
        WorkspaceOp::Read {
            scope,
            path,
            max_bytes,
        } => {
            let max_bytes = max_bytes.min(MAX_WORKSPACE_READ_BYTES);
            run_blocking(move || read(&canonical_root, scope, &path, max_bytes)).await
        }
        WorkspaceOp::Write {
            path,
            bytes_b64,
            append,
            expect,
            max_bytes,
        } => {
            let components = validate_relative_path(&path, WorkspaceScope::TaskState)
                .map_err(|refusal| PullRpcError::path_refused(refusal.to_string()))?;
            let bytes = B64.decode(bytes_b64.as_bytes()).map_err(|err| {
                PullRpcError::bad_request(format!("workspace write: the body is not base64: {err}"))
            })?;
            let max_bytes = max_bytes.min(MAX_WORKSPACE_WRITE_BYTES);
            let relative: PathBuf = components.iter().collect();
            run_blocking(move || {
                write(
                    &canonical_root,
                    &path,
                    &relative,
                    &bytes,
                    append,
                    expect.as_ref(),
                    max_bytes,
                )
            })
            .await
        }
        WorkspaceOp::List {
            scope,
            path,
            max_depth,
            max_entries,
        } => {
            let max_depth = max_depth.clamp(1, MAX_WORKSPACE_LIST_DEPTH);
            let max_entries = max_entries.min(MAX_WORKSPACE_LIST_ENTRIES) as usize;
            run_blocking(move || list(&canonical_root, scope, &path, max_depth, max_entries, false))
                .await
        }
        WorkspaceOp::ListHashed {
            scope,
            path,
            max_depth,
            max_entries,
        } => {
            let max_depth = max_depth.clamp(1, MAX_WORKSPACE_LIST_DEPTH);
            let max_entries = max_entries.min(MAX_WORKSPACE_LIST_ENTRIES) as usize;
            run_blocking(move || list(&canonical_root, scope, &path, max_depth, max_entries, true))
                .await
        }
        WorkspaceOp::Remove { path, expect } => {
            let components = validate_relative_path(&path, WorkspaceScope::TaskState)
                .map_err(|refusal| PullRpcError::path_refused(refusal.to_string()))?;
            let relative: PathBuf = components.iter().collect();
            run_blocking(move || remove(&canonical_root, &path, &relative, expect.as_ref())).await
        }
        WorkspaceOp::SessionConversation {} => Err(PullRpcError::bad_request(
            "a session's recorded conversation is read by the executor daemon, never by the \
             workspace operation helper",
        )),
        WorkspaceOp::SnapshotDiff {
            snapshot_id,
            against,
        } => {
            let service = state.snapshot_service()?;
            let session_id = session_id.to_string();
            run_blocking(move || {
                require_session_snapshot(service.as_ref(), &session_id, &snapshot_id)?;
                require_session_snapshot(service.as_ref(), &session_id, &against)?;
                let diff =
                    service.diff_snapshots(&snapshot_id, &against).map_err(snapshot_error)?;
                json_result(&diff)
            })
            .await
        }
        WorkspaceOp::SnapshotDelete { snapshot_id } => {
            let service = state.snapshot_service()?;
            let session_id = session_id.to_string();
            run_blocking(move || {
                require_session_snapshot(service.as_ref(), &session_id, &snapshot_id)?;
                let deleted = service.delete_snapshot(&snapshot_id).map_err(snapshot_error)?;
                json_result(&deleted)
            })
            .await
        }
        WorkspaceOp::ForkDiscard { child_session_id } => {
            let service = state.snapshot_service()?;
            run_blocking(move || {
                discard_fork(
                    service.as_ref(),
                    &policy,
                    &canonical_root,
                    &child_session_id,
                )
            })
            .await
        }
        WorkspaceOp::Inspect { inspection } => inspect(&policy, &canonical_root, inspection).await,
        WorkspaceOp::AppendMilestoneEntry {
            milestone_id,
            entry,
        } => {
            run_blocking(move || {
                let file = ah_rest_server::handlers::sdk::append_milestone_entry_in_workspace(
                    &canonical_root,
                    &milestone_id,
                    &entry,
                )
                .map_err(inspection_error)?;
                json_result(&serde_json::json!({ "file": file }))
            })
            .await
        }
        WorkspaceOp::SnapshotCreate { name } => {
            let service = state.snapshot_service()?;
            let session_id = session_id.to_string();
            run_blocking(move || {
                let snapshot = service
                    .create_snapshot(CreateAgentHarborFsSnapshot {
                        workspace_path: canonical_root.to_string_lossy().into_owned(),
                        session_id: Some(session_id),
                        branch_id: None,
                        name,
                        org_id: None,
                    })
                    .map_err(snapshot_error)?;
                json_result(&snapshot)
            })
            .await
        }
        WorkspaceOp::SnapshotManifest {
            snapshot_id,
            query_json,
        } => {
            let service = state.snapshot_service()?;
            let session_id = session_id.to_string();
            run_blocking(move || {
                require_session_snapshot(service.as_ref(), &session_id, &snapshot_id)?;
                let query: ah_rest_api_contract::AgentHarborFsManifestQuery =
                    serde_json::from_str(&query_json).map_err(|err| {
                        PullRpcError::bad_request(format!("manifest query is not valid: {err}"))
                    })?;
                let manifest =
                    service.snapshot_manifest(&snapshot_id, &query).map_err(snapshot_error)?;
                json_result(&manifest)
            })
            .await
        }
        WorkspaceOp::SnapshotBlob {
            snapshot_id,
            algorithm,
            hash,
        } => {
            let service = state.snapshot_service()?;
            let session_id = session_id.to_string();
            run_blocking(move || {
                require_session_snapshot(service.as_ref(), &session_id, &snapshot_id)?;
                require_blob_in_snapshot(service.as_ref(), &snapshot_id, &hash)?;
                let blob = service.read_blob(&algorithm, &hash).map_err(snapshot_error)?;
                Ok(WorkspaceResult::Bytes {
                    bytes_b64: B64.encode(&blob.bytes),
                })
            })
            .await
        }
        WorkspaceOp::SnapshotMaterialize {
            snapshot_id,
            purpose,
        } => {
            let service = state.snapshot_service()?;
            let session_id = session_id.to_string();
            run_blocking(move || {
                materialize(
                    service.as_ref(),
                    &policy,
                    &canonical_root,
                    &session_id,
                    &snapshot_id,
                    purpose,
                )
            })
            .await
        }
    }
}

/// The root the server named, checked lexically: absolute, free of `..` and
/// of control characters.
fn lexical_root(root: &str) -> Result<&Path, PullRpcError> {
    let path = Path::new(root);
    if root.trim().is_empty() || !path.is_absolute() {
        return Err(PullRpcError::path_refused(format!(
            "the workspace root {root:?} is not an absolute path on this executor"
        )));
    }
    if root.chars().any(char::is_control) {
        return Err(PullRpcError::path_refused(format!(
            "the workspace root {root:?} has a control character"
        )));
    }
    if path.components().any(|component| matches!(component, Component::ParentDir)) {
        return Err(PullRpcError::path_refused(format!(
            "the workspace root {root:?} has a '..' component"
        )));
    }
    Ok(path)
}

/// Resolve the workspace root the server named: absolute, free of `..`, an
/// existing directory on this executor. The root is never created here.
fn resolve_root(root: &str) -> Result<PathBuf, PullRpcError> {
    let path = lexical_root(root)?;
    let canonical = dunce::canonicalize(path).map_err(|err| {
        PullRpcError::not_found(format!(
            "the workspace root {root:?} does not exist on this executor: {err}"
        ))
    })?;
    if !canonical.is_dir() {
        return Err(PullRpcError::not_found(format!(
            "the workspace root {root:?} is not a directory on this executor"
        )));
    }
    Ok(canonical)
}

fn open_root(root: &Path) -> Result<Dir, PullRpcError> {
    Dir::open_ambient_dir(root, cap_std::ambient_authority()).map_err(|err| {
        PullRpcError::not_found(format!(
            "the workspace root '{}' cannot be opened on this executor: {err}",
            root.display()
        ))
    })
}

/// Map an I/O error met while resolving `path` below the root.
///
/// cap-std reports a path that leads outside the root (through `..` or a
/// link) as `PermissionDenied`; that is a refused path, not a missing one.
fn io_error(path: &str, err: std::io::Error) -> PullRpcError {
    match err.kind() {
        std::io::ErrorKind::NotFound => {
            PullRpcError::not_found(format!("{path:?} does not exist in the workspace"))
        }
        std::io::ErrorKind::PermissionDenied => PullRpcError::path_refused(format!(
            "{path:?} cannot be reached inside the workspace: {err}"
        )),
        _ => PullRpcError::internal(format!("{path:?}: {err}")),
    }
}

fn relative_components(path: &str, scope: WorkspaceScope) -> Result<PathBuf, PullRpcError> {
    let components = validate_relative_path(path, scope)
        .map_err(|refusal| PullRpcError::path_refused(refusal.to_string()))?;
    Ok(components.iter().collect())
}

fn entry_kind(file_type: cap_std::fs::FileType) -> WorkspaceEntryKind {
    if file_type.is_symlink() {
        WorkspaceEntryKind::Link
    } else if file_type.is_dir() {
        WorkspaceEntryKind::Directory
    } else if file_type.is_file() {
        WorkspaceEntryKind::File
    } else {
        WorkspaceEntryKind::Other
    }
}

fn entry_from_metadata(path: &str, metadata: &cap_std::fs::Metadata) -> WorkspaceEntry {
    let modified_unix_nanos = metadata
        .modified()
        .ok()
        .map(cap_std::time::SystemTime::into_std)
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok());
    WorkspaceEntry {
        path: path.to_string(),
        kind: entry_kind(metadata.file_type()),
        size: metadata.len(),
        modified_unix_nanos,
        blake3: None,
    }
}

/// `result`, with a missing path below the root answered as
/// [`WorkspaceResult::Missing`] instead of an error.
fn missing_is_an_answer(
    path: &str,
    result: Result<WorkspaceResult, PullRpcError>,
) -> Result<WorkspaceResult, PullRpcError> {
    match result {
        Err(err) if err.code == "not_found" => Ok(WorkspaceResult::Missing {
            path: path.to_string(),
        }),
        other => other,
    }
}

fn stat(root: &Path, scope: WorkspaceScope, path: &str) -> Result<WorkspaceResult, PullRpcError> {
    let relative = relative_components(path, scope)?;
    let dir = open_root(root)?;
    missing_is_an_answer(
        path,
        dir.symlink_metadata(&relative)
            .map(|metadata| WorkspaceResult::Entry(entry_from_metadata(path, &metadata)))
            .map_err(|err| io_error(path, err)),
    )
}

/// Read a regular file below the root, never through a link at its last
/// component.
fn read_regular_file(
    dir: &Dir,
    path: &str,
    relative: &Path,
    max_bytes: u64,
) -> Result<(Vec<u8>, cap_std::fs::Metadata), PullRpcError> {
    let metadata = dir.symlink_metadata(relative).map_err(|err| io_error(path, err))?;
    if metadata.file_type().is_symlink() {
        return Err(PullRpcError::path_refused(format!(
            "{path:?} is a link; a workspace operation never follows one"
        )));
    }
    if !metadata.is_file() {
        return Err(PullRpcError::bad_request(format!(
            "{path:?} is not a regular file"
        )));
    }
    if metadata.len() > max_bytes {
        return Err(PullRpcError::too_large(format!(
            "{path:?} is {} bytes, over the {max_bytes}-byte limit",
            metadata.len()
        )));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    options.follow(FollowSymlinks::No);
    let file = dir.open_with(relative, &options).map_err(|err| io_error(path, err))?;
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| io_error(path, err))?;
    if bytes.len() as u64 > max_bytes {
        return Err(PullRpcError::too_large(format!(
            "{path:?} grew over the {max_bytes}-byte limit while it was read"
        )));
    }
    Ok((bytes, metadata))
}

fn read(
    root: &Path,
    scope: WorkspaceScope,
    path: &str,
    max_bytes: u64,
) -> Result<WorkspaceResult, PullRpcError> {
    let relative = relative_components(path, scope)?;
    let dir = open_root(root)?;
    let (bytes, metadata) = match read_regular_file(&dir, path, &relative, max_bytes) {
        Ok(read) => read,
        Err(err) => return missing_is_an_answer(path, Err(err)),
    };
    let mut entry = entry_from_metadata(path, &metadata);
    entry.size = bytes.len() as u64;
    entry.blake3 = Some(blake3::hash(&bytes).to_hex().to_string());
    Ok(WorkspaceResult::File {
        entry,
        bytes_b64: B64.encode(&bytes),
    })
}

fn write(
    root: &Path,
    path: &str,
    relative: &Path,
    bytes: &[u8],
    append: bool,
    expect: Option<&WorkspaceExpectation>,
    max_bytes: u64,
) -> Result<WorkspaceResult, PullRpcError> {
    let dir = open_root(root)?;
    let parent = relative.parent().filter(|parent| !parent.as_os_str().is_empty());
    let file_name = relative
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| PullRpcError::path_refused(format!("{path:?} names no file")))?
        .to_string();
    if let Some(parent) = parent {
        // A write never goes through a link (a symbolic link, or a Windows
        // junction), even one that stays inside the workspace: an agent can
        // re-aim a link between this check and the write, and only an
        // unlinked path is the same path both times.
        let mut prefix = PathBuf::new();
        for component in parent.components() {
            prefix.push(component);
            match dir.symlink_metadata(&prefix) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(PullRpcError::path_refused(format!(
                        "{path:?} goes through the link {}; a workspace write never follows one",
                        prefix.display()
                    )));
                }
                Ok(metadata) if !metadata.is_dir() => {
                    return Err(PullRpcError::bad_request(format!(
                        "{path:?}: {} is not a directory",
                        prefix.display()
                    )));
                }
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                Err(err) => return Err(io_error(path, err)),
            }
        }
        // Created below the root only: a component that leads outside it
        // fails to resolve.
        dir.create_dir_all(parent).map_err(|err| io_error(path, err))?;
    }
    // The target is replaced only if it is a regular file (or absent): never
    // a link, which the rename would replace but an agent may have aimed
    // anywhere, and never a directory.
    let existing = match dir.symlink_metadata(relative) {
        Ok(metadata) => Some(metadata),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(io_error(path, err)),
    };
    if let Some(metadata) = existing.as_ref() {
        if metadata.file_type().is_symlink() {
            return Err(PullRpcError::path_refused(format!(
                "{path:?} is a link; a workspace write never replaces one"
            )));
        }
        if !metadata.is_file() {
            return Err(PullRpcError::bad_request(format!(
                "{path:?} is not a regular file"
            )));
        }
    }
    let current = if existing.is_some() && (append || expect.is_some()) {
        Some(read_regular_file(&dir, path, relative, MAX_WORKSPACE_WRITE_BYTES)?.0)
    } else {
        None
    };
    let exists = existing.is_some();
    match expect {
        None => {}
        Some(WorkspaceExpectation::Absent) => {
            if exists {
                return Err(PullRpcError::precondition_failed(format!(
                    "{path:?} exists, and the write expected it not to"
                )));
            }
        }
        Some(WorkspaceExpectation::Blake3 { hash }) => {
            let actual =
                current.as_deref().map(|current| blake3::hash(current).to_hex().to_string());
            if actual.as_deref() != Some(hash.as_str()) {
                return Err(PullRpcError::precondition_failed(format!(
                    "{path:?} does not hold the content the write expected"
                )));
            }
        }
    }
    let content = if append {
        let mut content = current.unwrap_or_default();
        content.extend_from_slice(bytes);
        content
    } else {
        bytes.to_vec()
    };
    if content.len() as u64 > max_bytes {
        return Err(PullRpcError::too_large(format!(
            "{path:?} would be {} bytes, over the {max_bytes}-byte limit",
            content.len()
        )));
    }
    let temporary_name = format!(".{file_name}.ah-workspace-{}.tmp", uuid::Uuid::new_v4());
    let temporary = match parent {
        Some(parent) => parent.join(&temporary_name),
        None => PathBuf::from(&temporary_name),
    };
    let publish = || -> std::io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        options.follow(FollowSymlinks::No);
        let mut file = dir.open_with(&temporary, &options)?;
        file.write_all(&content)?;
        file.sync_all()?;
        drop(file);
        dir.rename(&temporary, &dir, relative)
    };
    if let Err(err) = publish() {
        let _ = dir.remove_file(&temporary);
        return Err(io_error(path, err));
    }
    let metadata = dir.symlink_metadata(relative).map_err(|err| io_error(path, err))?;
    let mut entry = entry_from_metadata(path, &metadata);
    entry.blake3 = Some(blake3::hash(&content).to_hex().to_string());
    Ok(WorkspaceResult::Entry(entry))
}

/// Remove the regular file `relative` below `.ah/`, compare-and-set against
/// `expect`. Nothing on the way to it, nor the file itself, may be a link: a
/// removal never acts through one.
fn remove(
    root: &Path,
    path: &str,
    relative: &Path,
    expect: Option<&WorkspaceExpectation>,
) -> Result<WorkspaceResult, PullRpcError> {
    let dir = open_root(root)?;
    let missing = || {
        Ok(WorkspaceResult::Missing {
            path: path.to_string(),
        })
    };
    if let Some(parent) = relative.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        let mut prefix = PathBuf::new();
        for component in parent.components() {
            prefix.push(component);
            match dir.symlink_metadata(&prefix) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(PullRpcError::path_refused(format!(
                        "{path:?} goes through the link {}; a workspace removal never follows one",
                        prefix.display()
                    )));
                }
                Ok(metadata) if !metadata.is_dir() => {
                    return Err(PullRpcError::bad_request(format!(
                        "{path:?}: {} is not a directory",
                        prefix.display()
                    )));
                }
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    return match expect {
                        Some(WorkspaceExpectation::Blake3 { .. }) => {
                            Err(PullRpcError::precondition_failed(format!(
                                "{path:?} does not exist, and the removal expected content"
                            )))
                        }
                        _ => missing(),
                    };
                }
                Err(err) => return Err(io_error(path, err)),
            }
        }
    }
    let metadata = match dir.symlink_metadata(relative) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return match expect {
                Some(WorkspaceExpectation::Blake3 { .. }) => {
                    Err(PullRpcError::precondition_failed(format!(
                        "{path:?} does not exist, and the removal expected content"
                    )))
                }
                _ => missing(),
            };
        }
        Err(err) => return Err(io_error(path, err)),
    };
    if metadata.file_type().is_symlink() {
        return Err(PullRpcError::path_refused(format!(
            "{path:?} is a link; a workspace removal never acts on one"
        )));
    }
    if !metadata.is_file() {
        return Err(PullRpcError::bad_request(format!(
            "{path:?} is not a regular file"
        )));
    }
    match expect {
        None => {}
        Some(WorkspaceExpectation::Absent) => {
            return Err(PullRpcError::precondition_failed(format!(
                "{path:?} exists, and the removal expected it not to"
            )));
        }
        Some(WorkspaceExpectation::Blake3 { hash }) => {
            let (current, _) = read_regular_file(&dir, path, relative, MAX_WORKSPACE_WRITE_BYTES)?;
            if blake3::hash(&current).to_hex().as_str() != hash.as_str() {
                return Err(PullRpcError::precondition_failed(format!(
                    "{path:?} does not hold the content the removal expected"
                )));
            }
        }
    }
    dir.remove_file(relative).map_err(|err| io_error(path, err))?;
    missing()
}

/// The user turns of the session recording at `recording` (none when there is
/// no recording), newest kept within [`MAX_SESSION_CONVERSATION_BYTES`].
fn session_conversation(recording: Option<&Path>) -> Result<WorkspaceResult, PullRpcError> {
    let Some(recording) = recording else {
        return json_result(&serde_json::json!({ "turns": [], "events": 0 }));
    };
    let timeline = crate::session_file_cmd::recorded_timeline(recording).map_err(|err| {
        PullRpcError::internal(format!(
            "this executor's recording of the session cannot be read: {err:#}"
        ))
    })?;
    let turns = ah_core::replay_turns(&timeline, timeline.len(), &[]);
    let (turns, truncated) = newest_turns_within(turns, MAX_SESSION_CONVERSATION_BYTES);
    json_result(&serde_json::json!({
        "turns": turns,
        "events": timeline.len(),
        "truncated": truncated,
    }))
}

/// The newest of `turns` whose text fits in `limit` bytes, in their order, and
/// whether any older one was left out.
fn newest_turns_within(turns: Vec<String>, limit: usize) -> (Vec<String>, bool) {
    let mut kept = Vec::new();
    let mut used = 0usize;
    let total = turns.len();
    for turn in turns.into_iter().rev() {
        if used.saturating_add(turn.len()) > limit {
            break;
        }
        used += turn.len();
        kept.push(turn);
    }
    kept.reverse();
    let truncated = kept.len() < total;
    (kept, truncated)
}

/// Discard the fork a [`MaterializePurpose::Fork`] made for `child_session_id`
/// beside the workspace at `root`: the AgentHarborFS branch registered for it,
/// then its directory. The directories on the way are opened as real
/// directories ([`real_subdir`]), and a link in the fork's place is removed as
/// the link, never followed; `remove_dir_all` removes a link inside the fork
/// as the link.
fn discard_fork(
    service: &AgentHarborFsSnapshotService,
    policy: &WorkspaceRootPolicy,
    root: &Path,
    child_session_id: &str,
) -> Result<WorkspaceResult, PullRpcError> {
    let child = safe_component("child session", child_session_id)?;
    let base = root.parent().ok_or_else(|| {
        PullRpcError::path_refused(format!(
            "the workspace root '{}' has no parent to discard a fork beside",
            root.display()
        ))
    })?;
    policy.check_materialization_base(base)?;
    let branches = service
        .list_branches(&ah_rest_api_contract::ListAgentHarborFsBranchesQuery {
            workspace_path: None,
            session_id: Some(child_session_id.to_string()),
        })
        .map_err(snapshot_error)?;
    let mut discarded = false;
    for branch in branches.branches {
        match service.delete_branch(&branch.id) {
            Ok(_) => discarded = true,
            Err(ServerError::NotFound(_)) => {}
            Err(err) => return Err(snapshot_error(err)),
        }
    }
    let base_dir = Dir::open_ambient_dir(base, cap_std::ambient_authority())
        .map_err(|err| materialize_io(&base.display().to_string(), err))?;
    let area = match base_dir.symlink_metadata(".ah-session-branches") {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return json_result(&serde_json::json!({ "discarded": discarded }));
        }
        Err(err) => return Err(materialize_io(".ah-session-branches", err)),
        Ok(_) => real_subdir(&base_dir, ".ah-session-branches")?,
    };
    match area.symlink_metadata(&child) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            area.remove_dir_all(&child).map_err(|err| materialize_io(&child, err))?;
            discarded = true;
        }
        Ok(_) => {
            area.remove_file_or_symlink(&child).map_err(|err| materialize_io(&child, err))?;
            discarded = true;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(materialize_io(&child, err)),
    }
    json_result(&serde_json::json!({ "discarded": discarded }))
}

/// Whether `op` reads only this executor's snapshot store, not the workspace:
/// its root is checked as spelled (never one of the daemon's directories), and
/// need not exist any more.
fn reads_only_the_snapshot_store(op: &WorkspaceOp) -> bool {
    matches!(
        op,
        WorkspaceOp::SnapshotManifest { .. }
            | WorkspaceOp::SnapshotBlob { .. }
            | WorkspaceOp::SnapshotDiff { .. }
            | WorkspaceOp::SnapshotDelete { .. }
    )
}

fn list(
    root: &Path,
    scope: WorkspaceScope,
    path: &str,
    max_depth: u32,
    max_entries: usize,
    hash: bool,
) -> Result<WorkspaceResult, PullRpcError> {
    let dir = open_root(root)?;
    let (base, prefix) = if path.is_empty() {
        if scope == WorkspaceScope::TaskState {
            return Err(PullRpcError::path_refused(
                "a task-state listing names a directory below .ah/",
            ));
        }
        (
            dir.try_clone().map_err(|err| io_error(path, err))?,
            String::new(),
        )
    } else {
        let relative = relative_components(path, scope)?;
        let metadata = match dir.symlink_metadata(&relative) {
            Ok(metadata) => metadata,
            Err(err) => return missing_is_an_answer(path, Err(io_error(path, err))),
        };
        if metadata.file_type().is_symlink() {
            return Err(PullRpcError::path_refused(format!(
                "{path:?} is a link; a workspace listing never follows one"
            )));
        }
        if !metadata.is_dir() {
            return Err(PullRpcError::bad_request(format!(
                "{path:?} is not a directory"
            )));
        }
        (
            dir.open_dir(&relative).map_err(|err| io_error(path, err))?,
            format!("{path}/"),
        )
    };
    let mut entries = Vec::new();
    let mut truncated = false;
    walk(
        &base,
        &prefix,
        Walk {
            depth: 1,
            max_depth,
            max_entries,
            hash,
        },
        &mut entries,
        &mut truncated,
    )
    .map_err(|err| io_error(path, err))?;
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(WorkspaceResult::Listing { entries, truncated })
}

/// How deep a listing is, and what it records.
#[derive(Clone, Copy)]
struct Walk {
    depth: u32,
    max_depth: u32,
    max_entries: usize,
    /// Record each regular file's BLAKE3 ([`WorkspaceOp::ListHashed`]).
    hash: bool,
}

/// The BLAKE3 of the regular file `name` below `dir`, opened without
/// following a link; `None` for a file over [`MAX_WORKSPACE_READ_BYTES`].
fn file_blake3(dir: &Dir, name: &std::ffi::OsStr) -> std::io::Result<Option<String>> {
    let mut options = OpenOptions::new();
    options.read(true);
    options.follow(FollowSymlinks::No);
    let file = dir.open_with(name, &options)?;
    let mut hasher = blake3::Hasher::new();
    let copied = std::io::copy(&mut file.take(MAX_WORKSPACE_READ_BYTES + 1), &mut hasher)?;
    Ok((copied <= MAX_WORKSPACE_READ_BYTES).then(|| hasher.finalize().to_hex().to_string()))
}

fn walk(
    dir: &Dir,
    prefix: &str,
    walk_at: Walk,
    out: &mut Vec<WorkspaceEntry>,
    truncated: &mut bool,
) -> std::io::Result<()> {
    let Walk {
        depth,
        max_depth,
        max_entries,
        hash,
    } = walk_at;
    for entry in dir.entries()? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            // A name that is not UTF-8 cannot be addressed by a workspace path.
            continue;
        };
        if out.len() >= max_entries {
            *truncated = true;
            return Ok(());
        }
        let file_type = entry.file_type()?;
        let path = format!("{prefix}{name}");
        let metadata = entry.metadata()?;
        let mut workspace_entry = entry_from_metadata(&path, &metadata);
        workspace_entry.kind = entry_kind(file_type);
        if hash && workspace_entry.kind == WorkspaceEntryKind::File {
            workspace_entry.blake3 = file_blake3(dir, &entry.file_name())?;
        }
        out.push(workspace_entry);
        if file_type.is_dir() && !file_type.is_symlink() && depth < max_depth {
            let child = entry.open_dir()?;
            walk(
                &child,
                &format!("{path}/"),
                Walk {
                    depth: depth + 1,
                    ..walk_at
                },
                out,
                truncated,
            )?;
            if *truncated {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Run an inspection with the same code a local server runs on its own
/// workspace, against this executor's workspace. Every `git` it runs is the
/// hardened invocation ([`hardened_git`]).
async fn inspect(
    policy: &WorkspaceRootPolicy,
    root: &Path,
    inspection: WorkspaceInspection,
) -> Result<WorkspaceResult, PullRpcError> {
    let root_text = root.to_string_lossy().into_owned();
    match inspection {
        WorkspaceInspection::TaskDiff { task_id } => {
            let git = {
                let policy = policy.clone();
                let root = root.to_path_buf();
                tokio::task::spawn_blocking(move || hardened_git(&policy, &root))
                    .await
                    .map_err(|err| {
                        PullRpcError::internal(format!("the git preparation did not finish: {err}"))
                    })??
            };
            let diff = ah_rest_server::handlers::tasks::workspace_task_diff_with(
                &git, &task_id, &root_text,
            )
            .await
            .map_err(inspection_error)?;
            json_result(&diff)
        }
        WorkspaceInspection::TaskMilestones { task_id, prompt } => {
            let progress = ah_rest_server::handlers::milestones::workspace_milestone_progress(
                &task_id, &root_text, &prompt,
            )
            .await
            .map_err(inspection_error)?;
            json_result(&progress)
        }
        WorkspaceInspection::ResolvePath { request_json } => {
            let request: ah_rest_api_contract::ResolvePathRequest =
                serde_json::from_str(&request_json).map_err(|err| {
                    PullRpcError::bad_request(format!("resolve-path request is not valid: {err}"))
                })?;
            let root = root.to_path_buf();
            run_blocking(move || {
                let response =
                    ah_rest_server::handlers::sessions::resolve_path_in_workspace(&root, &request)
                        .map_err(inspection_error)?;
                json_result(&response)
            })
            .await
        }
        WorkspaceInspection::LinkedWorktree { path } => {
            let policy = policy.clone();
            let root = root.to_path_buf();
            run_blocking(move || {
                let git = hardened_git(&policy, &root)?;
                let resolved = ah_rest_server::sub_session_workspace::resolve_path_with(
                    &git,
                    &ah_rest_server::sub_session_workspace::PathRequest { path },
                    &root_text,
                )
                .map_err(PullRpcError::bad_request)?;
                // The worktree list is the repository's own data, which its
                // agent can edit: the worktree a sub-session will run in must
                // be a root this executor serves like any other.
                policy.check(Path::new(&resolved.mount_path))?;
                json_result(&resolved)
            })
            .await
        }
    }
}

/// The hardened `git` for inspections of the repository at `repo`
/// ([`GitInvocation::hardened_for`]), once the repository's git directory and
/// common directory, which a `.git` file or a linked worktree can place
/// anywhere, are known not to be one of the daemon's own.
fn hardened_git(policy: &WorkspaceRootPolicy, repo: &Path) -> Result<GitInvocation, PullRpcError> {
    let git = GitInvocation::hardened_for(repo);
    // An older git refuses `--path-format=absolute`, which would read as "not
    // a repository" below and skip the check: refuse instead (fail closed).
    require_hardened_git(&git)?;
    let output = git
        .std_command(
            repo,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-dir",
                "--git-common-dir",
                "--show-toplevel",
            ],
        )
        .reliable_output()
        .map_err(|err| PullRpcError::internal(format!("git cannot be run here: {err}")))?;
    // A supported git fails here only for a directory that is not (or not
    // usably: corrupt, or refused by `safe.directory`) a repository, where
    // every later git fails the same way: there is nothing to protect.
    if output.status.success() {
        // The git directory, the common directory, and the work tree
        // (`core.worktree` in the repository's own configuration can put it
        // anywhere).
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let dir = PathBuf::from(line);
            let dir = dunce::canonicalize(&dir).unwrap_or(dir);
            policy.check_not_protected(&dir)?;
        }
    }
    Ok(git)
}

/// Refuse to inspect with a git older than
/// [`ah_rest_server::git_invocation::MIN_HARDENED_GIT_VERSION`] (or one that
/// cannot be run). Asked once per process.
fn require_hardened_git(git: &GitInvocation) -> Result<(), PullRpcError> {
    static VERSION: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    check_hardened_git_version(*VERSION.get_or_init(|| git.version()))
}

/// [`require_hardened_git`]'s decision for the `(major, minor)` git reported
/// (`None`: it cannot be run).
fn check_hardened_git_version(version: Option<(u32, u32)>) -> Result<(), PullRpcError> {
    let minimum = ah_rest_server::git_invocation::MIN_HARDENED_GIT_VERSION;
    match version {
        Some(version) if version >= minimum => Ok(()),
        Some((major, minor)) => Err(PullRpcError::internal(format!(
            "this executor's git is {major}.{minor}; a hosted workspace inspection needs \
             git {}.{} or later",
            minimum.0, minimum.1
        ))),
        None => Err(PullRpcError::internal(
            "this executor cannot run git, which a hosted workspace inspection needs",
        )),
    }
}

/// Warn, at startup, when this executor's git cannot run hosted workspace
/// inspections ([`require_hardened_git`]): each one would be refused.
pub fn warn_unless_git_supports_hardened_inspections() {
    let minimum = ah_rest_server::git_invocation::MIN_HARDENED_GIT_VERSION;
    match GitInvocation::plain().version() {
        Some(version) if version >= minimum => {}
        found => tracing::warn!(
            component = "executor-workspace",
            ?found,
            "this executor's git cannot run hosted workspace inspections (git {}.{} or \
             later is needed): every task diff, milestone, resolve-path and linked-worktree \
             inspection will be refused",
            minimum.0,
            minimum.1
        ),
    }
}

/// The snapshot must exist in this executor's service and belong to the
/// session the operation acts for; otherwise it is answered as missing.
fn require_session_snapshot(
    service: &dyn AgentHarborFsSnapshotManager,
    session_id: &str,
    snapshot_id: &str,
) -> Result<ah_rest_api_contract::SnapshotMetadata, PullRpcError> {
    let not_found = || {
        PullRpcError::not_found(format!(
            "snapshot '{snapshot_id}' of this session is not held by this executor"
        ))
    };
    let snapshot = service.get_snapshot(snapshot_id).map_err(|_| not_found())?;
    if snapshot.session_id.as_deref() != Some(session_id) {
        return Err(not_found());
    }
    Ok(snapshot)
}

/// A content hash is not a capability (`specs/Hosted-Tenant-Isolation.md`
/// design rule 12): the blob is released only if the named snapshot contains
/// it.
fn require_blob_in_snapshot(
    service: &dyn AgentHarborFsSnapshotManager,
    snapshot_id: &str,
    hash: &str,
) -> Result<(), PullRpcError> {
    let mut cursor = None;
    loop {
        let page = service
            .snapshot_manifest(
                snapshot_id,
                &ah_rest_api_contract::AgentHarborFsManifestQuery {
                    prefix: None,
                    limit: Some(10_000),
                    cursor: cursor.take(),
                    token: None,
                },
            )
            .map_err(snapshot_error)?;
        if page.entries.iter().any(|entry| {
            entry.hash == hash
                && entry.kind != ah_rest_api_contract::AgentHarborFsManifestEntryKind::Directory
        }) {
            return Ok(());
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => {
                return Err(PullRpcError::not_found(format!(
                    "snapshot '{snapshot_id}' does not contain blob '{hash}'"
                )));
            }
        }
    }
}

/// One path component naming a snapshot or a session, safe to join below a
/// directory.
fn safe_component(kind: &str, value: &str) -> Result<String, PullRpcError> {
    let valid = !value.is_empty()
        && value.len() <= 128
        && value != "."
        && value != ".."
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'));
    if valid {
        Ok(value.to_string())
    } else {
        Err(PullRpcError::path_refused(format!(
            "{kind} {value:?} is not a safe path component"
        )))
    }
}

/// An I/O failure while materializing below `area`.
fn materialize_io(area: &str, err: std::io::Error) -> PullRpcError {
    match err.kind() {
        std::io::ErrorKind::PermissionDenied => PullRpcError::path_refused(format!(
            "{area} cannot be materialized without leaving its directory: {err}"
        )),
        _ => PullRpcError::internal(format!("materialize {area}: {err}")),
    }
}

/// Open `name` below `parent` as a real directory, creating it when absent;
/// a link (a symbolic link or a Windows junction) or a non-directory in its
/// place is refused, never followed.
fn real_subdir(parent: &Dir, name: &str) -> Result<Dir, PullRpcError> {
    match parent.symlink_metadata(name) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(PullRpcError::path_refused(format!(
                "{name} is a link; an executor never materializes through one"
            )));
        }
        Ok(metadata) if !metadata.is_dir() => {
            return Err(PullRpcError::path_refused(format!(
                "{name} is not a directory"
            )));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => match parent.create_dir(name) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(materialize_io(name, err)),
        },
        Err(err) => return Err(materialize_io(name, err)),
    }
    // Opened without following a link, so one raced into its place since the
    // check above fails here.
    parent.open_dir_nofollow(name).map_err(|err| materialize_io(name, err))
}

/// Copy the snapshot content below `source` into the empty directory
/// `target`, through handles only: every entry is created new below
/// `target` (never opened through a link), and a link in the content is
/// recreated as a link, never followed.
fn copy_tree(source: &Dir, target: &Dir) -> std::io::Result<()> {
    for entry in source.entries()? {
        let entry = entry?;
        let name = entry.file_name();
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            copy_link(source, target, &name)?;
        } else if file_type.is_dir() {
            target.create_dir(&name)?;
            let from = source.open_dir_nofollow(&name)?;
            let to = target.open_dir_nofollow(&name)?;
            copy_tree(&from, &to)?;
        } else if file_type.is_file() {
            let mut read = OpenOptions::new();
            read.read(true);
            read.follow(FollowSymlinks::No);
            let mut from = source.open_with(&name, &read)?;
            let mut write = OpenOptions::new();
            write.write(true).create_new(true);
            write.follow(FollowSymlinks::No);
            let mut to = target.open_with(&name, &write)?;
            std::io::copy(&mut from, &mut to)?;
            to.set_permissions(from.metadata()?.permissions())?;
        }
    }
    Ok(())
}

/// A link in snapshot content is recreated as the same link (Unix), as the
/// snapshot service's own materialization does.
#[cfg(unix)]
fn copy_link(source: &Dir, target: &Dir, name: &std::ffi::OsStr) -> std::io::Result<()> {
    let link = source.read_link_contents(name)?;
    target.symlink_contents(link, name)
}

/// Windows: a link in snapshot content cannot be recreated without privilege,
/// so it fails, as the snapshot service's own materialization does
/// (`copy_symlink`).
#[cfg(not(unix))]
fn copy_link(_source: &Dir, _target: &Dir, name: &std::ffi::OsStr) -> std::io::Result<()> {
    Err(std::io::Error::other(format!(
        "snapshot link '{}' cannot be copied on this platform",
        name.to_string_lossy()
    )))
}

/// Materialize a session snapshot as a seek view or a fork.
///
/// Both live beside the workspace, never inside it, so a later snapshot of the
/// workspace does not capture them: below `.ah-session-seek/` and
/// `.ah-session-branches/` in the workspace's parent, which must itself be
/// inside the served roots. Whoever can write beside the workspace (its agent,
/// when the parent is its own) can put a link there, so every directory on the
/// way is opened as a real directory through a capability handle and the
/// content is copied through handles ([`copy_tree`]): nothing is ever written
/// through a pre-existing link.
fn materialize(
    service: &AgentHarborFsSnapshotService,
    policy: &WorkspaceRootPolicy,
    root: &Path,
    session_id: &str,
    snapshot_id: &str,
    purpose: MaterializePurpose,
) -> Result<WorkspaceResult, PullRpcError> {
    let snapshot = require_session_snapshot(service, session_id, snapshot_id)?;
    let base = root.parent().ok_or_else(|| {
        PullRpcError::path_refused(format!(
            "the workspace root '{}' has no parent to materialize beside",
            root.display()
        ))
    })?;
    policy.check_materialization_base(base)?;
    let base_dir = Dir::open_ambient_dir(base, cap_std::ambient_authority())
        .map_err(|err| materialize_io(&base.display().to_string(), err))?;
    let content = service.snapshot_content_dir(&snapshot.id).map_err(snapshot_error)?;
    let source = Dir::open_ambient_dir(&content, cap_std::ambient_authority()).map_err(|err| {
        PullRpcError::internal(format!(
            "open the content of snapshot '{snapshot_id}': {err}"
        ))
    })?;
    match purpose {
        MaterializePurpose::Seek => {
            let session = safe_component("session", session_id)?;
            let snapshot_name = safe_component("snapshot", snapshot_id)?;
            let area = real_subdir(&base_dir, ".ah-session-seek")?;
            let session_dir = real_subdir(&area, &session)?;
            // A seek view is replaced each time. What is in its place is
            // removed as what it is: a link as the link (never its target), a
            // directory with its content.
            match session_dir.symlink_metadata(&snapshot_name) {
                Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
                    session_dir
                        .remove_dir_all(&snapshot_name)
                        .map_err(|err| materialize_io(&snapshot_name, err))?;
                }
                Ok(_) => session_dir
                    .remove_file_or_symlink(&snapshot_name)
                    .map_err(|err| materialize_io(&snapshot_name, err))?,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(materialize_io(&snapshot_name, err)),
            }
            session_dir
                .create_dir(&snapshot_name)
                .map_err(|err| materialize_io(&snapshot_name, err))?;
            let target = session_dir
                .open_dir_nofollow(&snapshot_name)
                .map_err(|err| materialize_io(&snapshot_name, err))?;
            copy_tree(&source, &target).map_err(|err| materialize_io(&snapshot_name, err))?;
            let mount = base.join(".ah-session-seek").join(&session).join(&snapshot_name);
            json_result(&serde_json::json!({
                "mountPath": mount.to_string_lossy(),
                "snapshot": snapshot,
            }))
        }
        MaterializePurpose::Fork {
            child_session_id,
            branch_name,
        } => {
            let child = safe_component("child session", &child_session_id)?;
            let area = real_subdir(&base_dir, ".ah-session-branches")?;
            let exists = || {
                PullRpcError::precondition_failed(format!(
                    "the branch workspace '{child}' already exists on this executor"
                ))
            };
            match area.symlink_metadata(&child) {
                Ok(_) => return Err(exists()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(materialize_io(&child, err)),
            }
            match area.create_dir(&child) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Err(exists());
                }
                Err(err) => return Err(materialize_io(&child, err)),
            }
            let target =
                area.open_dir_nofollow(&child).map_err(|err| materialize_io(&child, err))?;
            copy_tree(&source, &target).map_err(|err| materialize_io(&child, err))?;
            let mount = base.join(".ah-session-branches").join(&child);
            let branch = service
                .create_branch(CreateAgentHarborFsBranch {
                    from_snapshot: snapshot.id.clone(),
                    session_id: Some(child_session_id),
                    name: branch_name,
                    workspace_path: Some(mount.to_string_lossy().into_owned()),
                    org_id: None,
                })
                .map_err(snapshot_error)?;
            json_result(&serde_json::json!({
                "mountPath": mount.to_string_lossy(),
                "snapshot": snapshot,
                "branch": branch,
            }))
        }
    }
}

fn json_result<T: serde::Serialize>(value: &T) -> Result<WorkspaceResult, PullRpcError> {
    serde_json::to_string(value)
        .map(|body_json| WorkspaceResult::Json { body_json })
        .map_err(|err| PullRpcError::internal(format!("encode the workspace result: {err}")))
}

/// The detail of a server error, including the internal ones the REST layer
/// would suppress: this travels to the server, never to a REST client as is.
fn server_error_detail(err: &ServerError) -> String {
    match err {
        ServerError::Internal(detail) => detail.clone(),
        other => other.to_string(),
    }
}

fn snapshot_error(err: ServerError) -> PullRpcError {
    match &err {
        ServerError::NotFound(detail) => PullRpcError::not_found(detail.clone()),
        ServerError::BadRequest(detail) => PullRpcError::bad_request(detail.clone()),
        _ => PullRpcError::internal(format!(
            "the executor's snapshot service failed: {}",
            server_error_detail(&err)
        )),
    }
}

fn inspection_error(err: ServerError) -> PullRpcError {
    match &err {
        ServerError::NotFound(detail) => PullRpcError::not_found(detail.clone()),
        ServerError::BadRequest(detail) => PullRpcError::bad_request(detail.clone()),
        ServerError::PayloadTooLarge(detail) => PullRpcError::too_large(detail.clone()),
        _ => PullRpcError::internal(format!(
            "the workspace inspection failed: {}",
            server_error_detail(&err)
        )),
    }
}

async fn run_blocking<F>(job: F) -> Result<WorkspaceResult, PullRpcError>
where
    F: FnOnce() -> Result<WorkspaceResult, PullRpcError> + Send + 'static,
{
    tokio::task::spawn_blocking(job).await.map_err(|err| {
        PullRpcError::internal(format!("the workspace operation did not finish: {err}"))
    })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;

    /// State serving workspaces below `outer`, in this process, with its
    /// snapshot store at `outer/snapshots`.
    fn test_state(outer: &Path) -> ExecutorWorkspaceState {
        ExecutorWorkspaceState::new(WorkspaceRootPolicy::new([outer.to_path_buf()], []))
            .with_identity(IdentityMode::InProcess)
            .with_snapshot_root(outer.join("snapshots"))
    }

    /// State serving the one workspace `workspace`, in this process.
    fn workspace_state(workspace: &Path) -> ExecutorWorkspaceState {
        ExecutorWorkspaceState::new(WorkspaceRootPolicy::new([workspace.to_path_buf()], []))
            .with_identity(IdentityMode::InProcess)
    }

    fn op_read(path: &str) -> WorkspaceOp {
        WorkspaceOp::Read {
            scope: WorkspaceScope::TaskState,
            path: path.to_string(),
            max_bytes: MAX_WORKSPACE_READ_BYTES,
        }
    }

    fn op_write(path: &str, bytes: &[u8], append: bool) -> WorkspaceOp {
        WorkspaceOp::Write {
            path: path.to_string(),
            bytes_b64: B64.encode(bytes),
            append,
            expect: None,
            max_bytes: MAX_WORKSPACE_WRITE_BYTES,
        }
    }

    fn root_of(dir: &tempfile::TempDir) -> String {
        dir.path().to_string_lossy().into_owned()
    }

    fn file_bytes(result: WorkspaceResult) -> Vec<u8> {
        match result {
            WorkspaceResult::File { bytes_b64, .. } => B64.decode(bytes_b64).expect("base64"),
            other => panic!("expected a file, got {other:?}"),
        }
    }

    /// On Windows a test can make a directory junction without privileges; a
    /// junction inside the workspace that points outside it is never followed,
    /// for a read, a write or a listing.
    #[cfg(windows)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_junction_out_of_the_workspace_is_never_followed() {
        use ah_process_output::ReliableOutput;
        let outer = tempfile::tempdir().expect("outer");
        let workspace = outer.path().join("workspace");
        let elsewhere = outer.path().join("elsewhere");
        std::fs::create_dir_all(workspace.join(".ah")).expect("workspace");
        std::fs::create_dir_all(&elsewhere).expect("elsewhere");
        std::fs::write(elsewhere.join("secret.txt"), b"outside").expect("secret");
        let junction = workspace.join(".ah").join("escape");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&elsewhere)
            .reliable_output()
            .expect("run mklink");
        assert!(
            made.status.success(),
            "mklink /J: {}",
            String::from_utf8_lossy(&made.stderr)
        );
        let state = test_state(outer.path());
        let root = workspace.to_string_lossy().into_owned();
        let refused = serve(&state, "s", &root, op_read(".ah/escape/secret.txt"))
            .await
            .expect_err("a read through a junction out is refused");
        assert_eq!(refused.code, "path_refused", "{refused:?}");
        let refused = serve(
            &state,
            "s",
            &root,
            op_write(".ah/escape/secret.txt", b"x", false),
        )
        .await
        .expect_err("a write through a junction out is refused");
        assert_eq!(refused.code, "path_refused", "{refused:?}");
        assert_eq!(
            std::fs::read(elsewhere.join("secret.txt")).expect("secret"),
            b"outside"
        );
        let listing = serve(
            &state,
            "s",
            &root,
            WorkspaceOp::List {
                scope: WorkspaceScope::TaskState,
                path: ".ah".to_string(),
                max_depth: 8,
                max_entries: 100,
            },
        )
        .await
        .expect("list");
        let WorkspaceResult::Listing { entries, .. } = listing else {
            panic!("expected a listing");
        };
        assert!(
            entries.iter().all(|entry| !entry.path.contains("secret")),
            "a listing never descends through a junction: {entries:?}"
        );
    }

    /// Appending a milestone entry and reading the progress use the milestone
    /// files of the workspace, and neither one that a link outside leads to.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn milestone_operations_stay_in_the_workspace() {
        const PLAN: &str = "* Plan\n** M1: First\n";
        let outer = tempfile::tempdir().expect("outer");
        let workspace = outer.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::write(workspace.join("own.milestones.org"), PLAN).expect("own plan");
        let outside = outer.path().join("outside.milestones.org");
        std::fs::write(&outside, "* Outside\n** M2: Other\n").expect("outside plan");
        std::os::unix::fs::symlink(&outside, workspace.join("a.milestones.org")).expect("link");
        let state = test_state(outer.path());
        let root = workspace.to_string_lossy().into_owned();
        for milestone_id in ["M1", "M2"] {
            let answer = serve(
                &state,
                "s",
                &root,
                WorkspaceOp::AppendMilestoneEntry {
                    milestone_id: milestone_id.to_string(),
                    entry: format!("\n*** entry for {milestone_id}\n"),
                },
            )
            .await
            .expect("append");
            let WorkspaceResult::Json { body_json } = answer else {
                panic!("an append answers JSON");
            };
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&body_json).expect("JSON"),
                serde_json::json!({"file": "own.milestones.org"})
            );
        }
        let own = std::fs::read_to_string(workspace.join("own.milestones.org")).expect("own");
        assert!(
            own.contains("entry for M1") && own.contains("entry for M2"),
            "{own}"
        );
        assert_eq!(
            std::fs::read_to_string(&outside).expect("outside"),
            "* Outside\n** M2: Other\n"
        );
        let answer = serve(
            &state,
            "s",
            &root,
            WorkspaceOp::Inspect {
                inspection: WorkspaceInspection::TaskMilestones {
                    task_id: "t".to_string(),
                    prompt: "p".to_string(),
                },
            },
        )
        .await
        .expect("progress");
        let WorkspaceResult::Json { body_json } = answer else {
            panic!("an inspection answers JSON");
        };
        assert!(body_json.contains("own.milestones.org"), "{body_json}");
        assert!(!body_json.contains("a.milestones.org"), "{body_json}");
    }

    /// A snapshot is taken in the executor's own store and belongs to the
    /// session it was taken for: another session's manifest, blob, seek and
    /// fork of it are answered as missing. A blob is released only from a
    /// snapshot that contains it, and a fork holds the snapshot, not the
    /// workspace's later content.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn snapshots_belong_to_their_session_and_forks_hold_the_snapshot() {
        let outer = tempfile::tempdir().expect("outer");
        let workspace = outer.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::write(workspace.join("state.txt"), b"at the snapshot").expect("state");
        let state = test_state(outer.path());
        let root = workspace.to_string_lossy().into_owned();
        let WorkspaceResult::Json { body_json } = serve(
            &state,
            "session-a",
            &root,
            WorkspaceOp::SnapshotCreate {
                name: Some("s".to_string()),
            },
        )
        .await
        .expect("snapshot") else {
            panic!("a snapshot answers JSON");
        };
        let snapshot: ah_rest_api_contract::SnapshotMetadata =
            serde_json::from_str(&body_json).expect("snapshot metadata");
        std::fs::write(workspace.join("state.txt"), b"later").expect("move on");
        let manifest_op = |snapshot_id: &str| WorkspaceOp::SnapshotManifest {
            snapshot_id: snapshot_id.to_string(),
            query_json: "{}".to_string(),
        };
        let WorkspaceResult::Json { body_json } =
            serve(&state, "session-a", &root, manifest_op(&snapshot.id))
                .await
                .expect("manifest")
        else {
            panic!("a manifest answers JSON");
        };
        let manifest: ah_rest_api_contract::AgentHarborFsManifestResponse =
            serde_json::from_str(&body_json).expect("manifest");
        let entry = manifest
            .entries
            .iter()
            .find(|entry| entry.path == "state.txt")
            .expect("state.txt in the manifest")
            .clone();
        let other = serve(&state, "session-b", &root, manifest_op(&snapshot.id))
            .await
            .expect_err("another session's snapshot is missing");
        assert_eq!(other.code, "not_found");
        let WorkspaceResult::Bytes { bytes_b64 } = serve(
            &state,
            "session-a",
            &root,
            WorkspaceOp::SnapshotBlob {
                snapshot_id: snapshot.id.clone(),
                algorithm: manifest.algorithm.clone(),
                hash: entry.hash.clone(),
            },
        )
        .await
        .expect("blob") else {
            panic!("a blob answers bytes");
        };
        assert_eq!(B64.decode(bytes_b64).expect("base64"), b"at the snapshot");
        let unknown = serve(
            &state,
            "session-a",
            &root,
            WorkspaceOp::SnapshotBlob {
                snapshot_id: snapshot.id.clone(),
                algorithm: manifest.algorithm.clone(),
                hash: blake3::hash(b"not in the snapshot").to_hex().to_string(),
            },
        )
        .await
        .expect_err("a hash the snapshot does not contain is refused");
        assert_eq!(unknown.code, "not_found");
        let fork = WorkspaceOp::SnapshotMaterialize {
            snapshot_id: snapshot.id.clone(),
            purpose: MaterializePurpose::Fork {
                child_session_id: "child-1".to_string(),
                branch_name: None,
            },
        };
        let other = serve(&state, "session-b", &root, fork.clone())
            .await
            .expect_err("another session cannot fork the snapshot");
        assert_eq!(other.code, "not_found");
        let WorkspaceResult::Json { body_json } =
            serve(&state, "session-a", &root, fork).await.expect("fork")
        else {
            panic!("a fork answers JSON");
        };
        let forked: serde_json::Value = serde_json::from_str(&body_json).expect("fork body");
        let mount = PathBuf::from(forked["mountPath"].as_str().expect("mount"));
        assert!(mount.ends_with(Path::new(".ah-session-branches").join("child-1")));
        assert_eq!(
            std::fs::read(mount.join("state.txt")).expect("forked state"),
            b"at the snapshot"
        );
        assert!(forked["branch"]["id"].is_string(), "{forked}");
    }

    /// Batch E2: a hashed listing carries each regular file's BLAKE3 (none for
    /// a file over the read limit), and a removal is a compare-and-set below
    /// `.ah/` that never acts on or through a link.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_hashed_listing_and_a_removal_are_confined_compare_and_sets() {
        let outer = tempfile::tempdir().expect("outer");
        let workspace = outer.path().join("workspace");
        std::fs::create_dir_all(workspace.join(".ah/memory")).expect("memory");
        std::fs::write(workspace.join(".ah/memory/a.md"), b"alpha").expect("a");
        std::fs::write(workspace.join("src.rs"), b"outside the task state").expect("src");
        let large = vec![b'x'; usize::try_from(MAX_WORKSPACE_READ_BYTES).unwrap() + 1];
        std::fs::write(workspace.join(".ah/memory/large.bin"), &large).expect("large");
        let state = workspace_state(&workspace);
        let root = workspace.to_string_lossy().into_owned();
        let listing = serve(
            &state,
            "s",
            &root,
            WorkspaceOp::ListHashed {
                scope: WorkspaceScope::TaskState,
                path: ".ah".to_string(),
                max_depth: 4,
                max_entries: 100,
            },
        )
        .await
        .expect("hashed listing");
        let WorkspaceResult::Listing { entries, truncated } = listing else {
            panic!("a listing answers entries: {listing:?}");
        };
        assert!(!truncated);
        let hash_of = |path: &str| {
            entries
                .iter()
                .find(|entry| entry.path == path)
                .unwrap_or_else(|| panic!("{path} is listed: {entries:?}"))
                .blake3
                .clone()
        };
        assert_eq!(
            hash_of(".ah/memory/a.md"),
            Some(blake3::hash(b"alpha").to_hex().to_string())
        );
        assert_eq!(
            hash_of(".ah/memory/large.bin"),
            None,
            "over the limit: no hash"
        );
        assert_eq!(hash_of(".ah/memory"), None, "a directory has no hash");
        let plain = serve(
            &state,
            "s",
            &root,
            WorkspaceOp::List {
                scope: WorkspaceScope::TaskState,
                path: ".ah".to_string(),
                max_depth: 4,
                max_entries: 100,
            },
        )
        .await
        .expect("plain listing");
        let WorkspaceResult::Listing { entries, .. } = plain else {
            panic!("a listing answers entries");
        };
        assert!(
            entries.iter().all(|entry| entry.blake3.is_none()),
            "a plain listing hashes nothing"
        );

        let remove = |path: &str, expect: Option<WorkspaceExpectation>| WorkspaceOp::Remove {
            path: path.to_string(),
            expect,
        };
        let stale = serve(
            &state,
            "s",
            &root,
            remove(
                ".ah/memory/a.md",
                Some(WorkspaceExpectation::Blake3 {
                    hash: blake3::hash(b"not alpha").to_hex().to_string(),
                }),
            ),
        )
        .await
        .expect_err("a removal expecting other content is refused");
        assert_eq!(
            stale.code,
            ah_executor_control_proto::workspace::PRECONDITION_FAILED_CODE
        );
        assert!(workspace.join(".ah/memory/a.md").exists());
        let absent = serve(
            &state,
            "s",
            &root,
            remove(".ah/memory/a.md", Some(WorkspaceExpectation::Absent)),
        )
        .await
        .expect_err("a removal expecting no file is refused when there is one");
        assert_eq!(
            absent.code,
            ah_executor_control_proto::workspace::PRECONDITION_FAILED_CODE
        );
        let removed = serve(
            &state,
            "s",
            &root,
            remove(
                ".ah/memory/a.md",
                Some(WorkspaceExpectation::Blake3 {
                    hash: blake3::hash(b"alpha").to_hex().to_string(),
                }),
            ),
        )
        .await
        .expect("the expected content is removed");
        assert!(
            matches!(removed, WorkspaceResult::Missing { .. }),
            "{removed:?}"
        );
        assert!(!workspace.join(".ah/memory/a.md").exists());
        let again = serve(&state, "s", &root, remove(".ah/memory/a.md", None))
            .await
            .expect("a file already gone is not an error");
        assert!(matches!(again, WorkspaceResult::Missing { .. }));
        let expected_gone = serve(
            &state,
            "s",
            &root,
            remove(
                ".ah/memory/a.md",
                Some(WorkspaceExpectation::Blake3 {
                    hash: blake3::hash(b"alpha").to_hex().to_string(),
                }),
            ),
        )
        .await
        .expect_err("a removal expecting content of a file that is gone is refused");
        assert_eq!(
            expected_gone.code,
            ah_executor_control_proto::workspace::PRECONDITION_FAILED_CODE
        );
        for outside in ["src.rs", "../outside", ".ah/../src.rs"] {
            let refused = serve(&state, "s", &root, remove(outside, None))
                .await
                .expect_err("a removal outside .ah/ is refused");
            assert_eq!(refused.code, "path_refused", "{outside}: {refused:?}");
        }
        assert!(workspace.join("src.rs").exists());
        let directory = serve(&state, "s", &root, remove(".ah/memory", None))
            .await
            .expect_err("a directory is not removed");
        assert_eq!(directory.code, "bad_request", "{directory:?}");
        assert!(workspace.join(".ah/memory/large.bin").exists());
    }

    /// Batch E2 (Unix, where a test can make a symbolic link): a removal never
    /// acts on a link or goes through one.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_removal_never_acts_on_or_through_a_link() {
        let outer = tempfile::tempdir().expect("outer");
        let workspace = outer.path().join("workspace");
        let elsewhere = outer.path().join("elsewhere");
        std::fs::create_dir_all(workspace.join(".ah")).expect("workspace");
        std::fs::create_dir_all(&elsewhere).expect("elsewhere");
        std::fs::write(elsewhere.join("victim.md"), b"outside").expect("victim");
        std::os::unix::fs::symlink(&elsewhere, workspace.join(".ah/linked")).expect("dir link");
        std::os::unix::fs::symlink(elsewhere.join("victim.md"), workspace.join(".ah/file-link"))
            .expect("file link");
        let state = workspace_state(&workspace);
        let root = workspace.to_string_lossy().into_owned();
        for path in [".ah/linked/victim.md", ".ah/file-link"] {
            let refused = serve(
                &state,
                "s",
                &root,
                WorkspaceOp::Remove {
                    path: path.to_string(),
                    expect: None,
                },
            )
            .await
            .expect_err("a link is never acted on");
            assert_eq!(refused.code, "path_refused", "{path}: {refused:?}");
        }
        assert!(elsewhere.join("victim.md").exists());
        assert!(workspace.join(".ah/file-link").exists());
    }

    /// Batch E2: the executor answers the user turns of its own recording of
    /// the session the request acts for, located by the session id below its
    /// recordings directory, never by a path; a session it recorded nothing
    /// for has no turns; and the helper never reads a recording.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_session_conversation_comes_from_the_executors_own_recording() {
        let outer = tempfile::tempdir().expect("outer");
        let workspace = outer.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let recordings = outer.path().join("recordings");
        let recording = recordings.join("parent-1").join("events.ahr");
        std::fs::create_dir_all(recording.parent().unwrap()).expect("recording directory");
        {
            use ah_recorder::format::RecAgentEvent;
            let mut writer =
                ah_recorder::AhrWriter::create(&recording, ah_recorder::WriterConfig::default())
                    .expect("create a recording");
            for (index, event) in [
                ah_core::ObservedEventKind::UserMessage {
                    content: "first turn".to_string(),
                },
                ah_core::ObservedEventKind::AgentMessage {
                    content: "a reply".to_string(),
                    is_thinking: false,
                },
                ah_core::ObservedEventKind::UserMessage {
                    content: "second turn".to_string(),
                },
            ]
            .iter()
            .enumerate()
            {
                writer
                    .append_record_sync(ah_recorder::Record::AgentEvent(RecAgentEvent::new(
                        (index as u64 + 1) * 1_000,
                        index as u32,
                        0,
                        serde_json::to_vec(event).unwrap(),
                    )))
                    .expect("append");
            }
        }
        let state = workspace_state(&workspace).with_recordings_root(recordings.clone());
        let root = workspace.to_string_lossy().into_owned();
        let turns = |result: WorkspaceResult| -> Vec<String> {
            let WorkspaceResult::Json { body_json } = result else {
                panic!("a conversation answers JSON: {result:?}");
            };
            let body: serde_json::Value = serde_json::from_str(&body_json).unwrap();
            serde_json::from_value(body["turns"].clone()).unwrap()
        };
        let answer = serve(
            &state,
            "parent-1",
            &root,
            WorkspaceOp::SessionConversation {},
        )
        .await
        .expect("the parent's conversation");
        assert_eq!(turns(answer), ["first turn", "second turn"]);
        let none = serve(
            &state,
            "never-recorded",
            &root,
            WorkspaceOp::SessionConversation {},
        )
        .await
        .expect("no recording is no turns");
        assert!(turns(none).is_empty());
        let unsafe_id = serve(
            &state,
            "../parent-1",
            &root,
            WorkspaceOp::SessionConversation {},
        )
        .await
        .expect_err("a session id is a path component");
        assert_eq!(unsafe_id.code, "path_refused");
        let helper = perform(
            &state,
            "parent-1",
            &root,
            WorkspaceOp::SessionConversation {},
        )
        .await
        .expect_err("the helper never reads a recording");
        assert_eq!(helper.code, "bad_request");
        let (kept, truncated) = newest_turns_within(
            vec!["aaaa".to_string(), "bb".to_string(), "cc".to_string()],
            5,
        );
        assert_eq!(kept, ["bb", "cc"], "the newest turns that fit are kept");
        assert!(truncated);
    }

    /// Batch E2: a diff and a deletion act only on the session's own
    /// snapshots, and a fork discard removes the fork and its AgentHarborFS
    /// branch (a fork already gone is no error), never following a link in
    /// the fork's place.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn snapshot_diffs_deletions_and_fork_discards_belong_to_their_session() {
        let outer = tempfile::tempdir().expect("outer");
        let workspace = outer.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::write(workspace.join("state.txt"), b"one").expect("state");
        let state = test_state(outer.path());
        let root = workspace.to_string_lossy().into_owned();
        let snapshot = |name: &str| WorkspaceOp::SnapshotCreate {
            name: Some(name.to_string()),
        };
        let id_of = |result: WorkspaceResult| -> String {
            let WorkspaceResult::Json { body_json } = result else {
                panic!("a snapshot answers JSON");
            };
            serde_json::from_str::<ah_rest_api_contract::SnapshotMetadata>(&body_json)
                .expect("snapshot metadata")
                .id
        };
        let first = id_of(serve(&state, "session-a", &root, snapshot("one")).await.unwrap());
        std::fs::write(workspace.join("state.txt"), b"two").expect("move on");
        let second = id_of(serve(&state, "session-a", &root, snapshot("two")).await.unwrap());
        let other = id_of(serve(&state, "session-b", &root, snapshot("b")).await.unwrap());

        let diff = |id: &str, against: &str| WorkspaceOp::SnapshotDiff {
            snapshot_id: id.to_string(),
            against: against.to_string(),
        };
        let WorkspaceResult::Json { body_json } =
            serve(&state, "session-a", &root, diff(&second, &first)).await.expect("diff")
        else {
            panic!("a diff answers JSON");
        };
        assert!(body_json.contains("state.txt"), "{body_json}");
        for (session, id, against) in [
            ("session-b", second.as_str(), first.as_str()),
            ("session-a", second.as_str(), other.as_str()),
        ] {
            let refused = serve(&state, session, &root, diff(id, against))
                .await
                .expect_err("only the session's own snapshots are compared");
            assert_eq!(refused.code, "not_found", "{refused:?}");
        }
        let refused = serve(
            &state,
            "session-b",
            &root,
            WorkspaceOp::SnapshotDelete {
                snapshot_id: first.clone(),
            },
        )
        .await
        .expect_err("another session's snapshot is not deleted");
        assert_eq!(refused.code, "not_found");
        serve(
            &state,
            "session-a",
            &root,
            WorkspaceOp::SnapshotDelete {
                snapshot_id: first.clone(),
            },
        )
        .await
        .expect("the session's snapshot is deleted");
        let gone = serve(&state, "session-a", &root, diff(&second, &first))
            .await
            .expect_err("a deleted snapshot is gone");
        assert_eq!(gone.code, "not_found");

        let fork = WorkspaceOp::SnapshotMaterialize {
            snapshot_id: second.clone(),
            purpose: MaterializePurpose::Fork {
                child_session_id: "child-1".to_string(),
                branch_name: None,
            },
        };
        serve(&state, "session-a", &root, fork).await.expect("fork");
        let forks = outer.path().join(".ah-session-branches");
        assert!(forks.join("child-1").join("state.txt").exists());
        let discard = |child: &str| WorkspaceOp::ForkDiscard {
            child_session_id: child.to_string(),
        };
        let discarded = |result: WorkspaceResult| -> bool {
            let WorkspaceResult::Json { body_json } = result else {
                panic!("a discard answers JSON");
            };
            serde_json::from_str::<serde_json::Value>(&body_json).unwrap()["discarded"]
                .as_bool()
                .unwrap()
        };
        assert!(discarded(
            serve(&state, "session-a", &root, discard("child-1")).await.expect("discard")
        ));
        assert!(!forks.join("child-1").exists(), "the fork is gone");
        let service = state.snapshot_service().expect("the snapshot service");
        let branches = service
            .list_branches(&ah_rest_api_contract::ListAgentHarborFsBranchesQuery {
                workspace_path: None,
                session_id: Some("child-1".to_string()),
            })
            .expect("branches");
        assert!(branches.branches.is_empty(), "the fork's branch is gone");
        assert!(
            !discarded(serve(&state, "session-a", &root, discard("child-1")).await.expect("again")),
            "a fork already gone is no error"
        );
        let refused = serve(&state, "session-a", &root, discard("../escape"))
            .await
            .expect_err("a child id is a path component");
        assert_eq!(refused.code, "path_refused");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn writes_reads_appends_and_lists_task_state() {
        let workspace = tempfile::tempdir().expect("workspace");
        let state = workspace_state(workspace.path());
        let root = root_of(&workspace);
        serve(
            &state,
            "s",
            &root,
            op_write(".ah/memory/notes.md", b"one", false),
        )
        .await
        .expect("write");
        serve(
            &state,
            "s",
            &root,
            op_write(".ah/memory/notes.md", b"+two", true),
        )
        .await
        .expect("append");
        let read = serve(&state, "s", &root, op_read(".ah/memory/notes.md")).await.expect("read");
        assert_eq!(file_bytes(read), b"one+two");
        assert_eq!(
            std::fs::read(workspace.path().join(".ah").join("memory").join("notes.md"))
                .expect("on disk"),
            b"one+two"
        );
        let listing = serve(
            &state,
            "s",
            &root,
            WorkspaceOp::List {
                scope: WorkspaceScope::TaskState,
                path: ".ah".to_string(),
                max_depth: 4,
                max_entries: 100,
            },
        )
        .await
        .expect("list");
        let WorkspaceResult::Listing { entries, truncated } = listing else {
            panic!("expected a listing");
        };
        assert!(!truncated);
        let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, vec![".ah/memory", ".ah/memory/notes.md"]);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_write_is_compare_and_set() {
        let workspace = tempfile::tempdir().expect("workspace");
        let state = workspace_state(workspace.path());
        let root = root_of(&workspace);
        let with_expect = |expect| WorkspaceOp::Write {
            path: ".ah/graph/graph.json".to_string(),
            bytes_b64: B64.encode(b"{}"),
            append: false,
            expect: Some(expect),
            max_bytes: 64,
        };
        serve(
            &state,
            "s",
            &root,
            with_expect(WorkspaceExpectation::Absent),
        )
        .await
        .expect("absent holds for a new file");
        let again = serve(
            &state,
            "s",
            &root,
            with_expect(WorkspaceExpectation::Absent),
        )
        .await
        .expect_err("absent no longer holds");
        assert_eq!(again.code, "precondition_failed");
        let current = blake3::hash(b"{}").to_hex().to_string();
        serve(
            &state,
            "s",
            &root,
            with_expect(WorkspaceExpectation::Blake3 { hash: current }),
        )
        .await
        .expect("the current content matches");
        let stale = serve(
            &state,
            "s",
            &root,
            with_expect(WorkspaceExpectation::Blake3 {
                hash: blake3::hash(b"stale").to_hex().to_string(),
            }),
        )
        .await
        .expect_err("a stale expectation is refused");
        assert_eq!(stale.code, "precondition_failed");
        let too_large = serve(
            &state,
            "s",
            &root,
            WorkspaceOp::Write {
                path: ".ah/graph/graph.json".to_string(),
                bytes_b64: B64.encode([b'x'; 65]),
                append: false,
                expect: None,
                max_bytes: 64,
            },
        )
        .await
        .expect_err("over the limit");
        assert_eq!(too_large.code, "too_large");
        assert_eq!(
            std::fs::read(workspace.path().join(".ah/graph/graph.json")).expect("unchanged"),
            b"{}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn paths_outside_the_workspace_or_task_state_are_refused() {
        let outer = tempfile::tempdir().expect("outer");
        let workspace = outer.path().join("workspace");
        std::fs::create_dir_all(workspace.join(".ah")).expect("workspace");
        std::fs::write(outer.path().join("secret.txt"), b"outside").expect("secret");
        std::fs::write(workspace.join("src.txt"), b"source").expect("source");
        let state = test_state(outer.path());
        let root = workspace.to_string_lossy().into_owned();
        for path in [
            "../secret.txt",
            ".ah/../../secret.txt",
            "/etc/passwd",
            "C:/Windows/win.ini",
            ".ah\\..\\..\\secret.txt",
        ] {
            let refused = serve(&state, "s", &root, op_read(path))
                .await
                .expect_err("an escaping read is refused");
            assert_eq!(refused.code, "path_refused", "{path}: {refused:?}");
            let refused = serve(&state, "s", &root, op_write(path, b"x", false))
                .await
                .expect_err("an escaping write is refused");
            assert_eq!(refused.code, "path_refused", "{path}: {refused:?}");
        }
        let outside_state = serve(&state, "s", &root, op_write("src.txt", b"x", false))
            .await
            .expect_err("a write outside .ah/ is refused");
        assert_eq!(outside_state.code, "path_refused");
        assert_eq!(
            std::fs::read(workspace.join("src.txt")).expect("source"),
            b"source"
        );
        let relative_root = serve(&state, "s", "relative/root", op_read(".ah/x"))
            .await
            .expect_err("a relative root is refused");
        assert_eq!(relative_root.code, "path_refused");
        assert_eq!(
            std::fs::read(outer.path().join("secret.txt")).expect("secret"),
            b"outside"
        );
    }

    /// Spellings a platform interprets beyond the lexical rule never reach
    /// outside the workspace, or outside `.ah/` for a write: Win32 strips a
    /// trailing dot or space from a path component (`.. ` is `..` to Win32),
    /// maps reserved device names (`NUL`, `CON`), and treats `.AH` as `.ah`;
    /// `:` names a stream or a drive, and `\\?\`, `//server/share` and `C:x`
    /// are verbatim, UNC and drive-relative prefixes. Each is refused, or
    /// stays a file below `.ah/`; nothing outside the workspace or outside
    /// `.ah/` is read, created or changed.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn platform_path_spellings_never_leave_the_workspace_or_task_state() {
        let outer = tempfile::tempdir().expect("outer");
        let workspace = outer.path().join("workspace");
        std::fs::create_dir_all(workspace.join(".ah").join("sub")).expect("workspace");
        std::fs::write(outer.path().join("secret.txt"), b"outside").expect("secret");
        std::fs::write(workspace.join("src.txt"), b"source").expect("source");
        let state = test_state(outer.path());
        let root = workspace.to_string_lossy().into_owned();
        let names = |dir: &Path| -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .expect("list")
                .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        let outer_before = names(outer.path());
        // Refused by the lexical rule, read and write alike.
        for path in [
            ".AH/x",
            ".Ah/x",
            ".ah/x::$DATA",
            ".ah/x:stream",
            "\\\\?\\C:\\secret.txt",
            "//?/C:/secret.txt",
            "//server/share/x",
            "C:x",
            ".ah/C:x",
        ] {
            let refused = serve(&state, "s", &root, op_write(path, b"x", false))
                .await
                .expect_err("refused write");
            assert_eq!(refused.code, "path_refused", "{path}: {refused:?}");
            let refused = serve(&state, "s", &root, op_read(path)).await.expect_err("refused read");
            assert_eq!(refused.code, "path_refused", "{path}: {refused:?}");
        }
        // Lexically valid; the platform may interpret them. Whatever each
        // answers, it must not read the outside file or change anything
        // outside `.ah/`.
        for path in [
            ".ah/.. ",
            ".ah/..  ",
            ".ah/.. /.. /secret.txt",
            ".ah/sub/.. /.. /src.txt",
            ".ah/sub/.. ",
            ".ah/... ",
            ".ah/....",
            ".ah/x.",
            ".ah/x./y",
            ".ah/x /y",
            ".ah/NUL",
            ".ah/nul.txt",
            ".ah/CON",
            ".ah/CON/x",
            ".ah/AUX",
            ".ah/COM1",
            ".ah/CONIN$",
        ] {
            let read = tokio::time::timeout(
                std::time::Duration::from_secs(20),
                serve(&state, "s", &root, op_read(path)),
            )
            .await
            .unwrap_or_else(|_| panic!("{path}: a read did not answer"));
            if let Ok(WorkspaceResult::File { bytes_b64, .. }) = &read {
                let bytes = B64.decode(bytes_b64).expect("base64");
                assert_ne!(
                    bytes, b"outside",
                    "{path} read the file outside the workspace"
                );
                assert_ne!(bytes, b"source", "{path} read src.txt through .ah/");
            }
            let workspace_read = tokio::time::timeout(
                std::time::Duration::from_secs(20),
                serve(
                    &state,
                    "s",
                    &root,
                    WorkspaceOp::Read {
                        scope: WorkspaceScope::Workspace,
                        path: path.to_string(),
                        max_bytes: MAX_WORKSPACE_READ_BYTES,
                    },
                ),
            )
            .await
            .unwrap_or_else(|_| panic!("{path}: a workspace read did not answer"));
            if let Ok(WorkspaceResult::File { bytes_b64, .. }) = &workspace_read {
                let bytes = B64.decode(bytes_b64).expect("base64");
                assert_ne!(
                    bytes, b"outside",
                    "{path} read the file outside the workspace"
                );
            }
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(20),
                serve(&state, "s", &root, op_write(path, b"escaped", false)),
            )
            .await
            .unwrap_or_else(|_| panic!("{path}: a write did not answer"));
            assert_eq!(
                std::fs::read(outer.path().join("secret.txt")).expect("secret"),
                b"outside",
                "{path}"
            );
            assert_eq!(
                std::fs::read(workspace.join("src.txt")).expect("source"),
                b"source",
                "{path}"
            );
            assert_eq!(
                names(outer.path()),
                outer_before,
                "{path} created a file beside the workspace"
            );
            assert_eq!(
                names(&workspace),
                vec![".ah".to_string(), "src.txt".to_string()],
                "{path} created a file outside .ah/"
            );
        }
    }

    /// Make `link` a directory link to `target`: a symbolic link on Unix, a
    /// junction (which needs no privilege) on Windows.
    fn link_directory(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).expect("dir link");
        #[cfg(windows)]
        {
            use ah_process_output::ReliableOutput;
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .reliable_output()
                .expect("run mklink");
            assert!(
                made.status.success(),
                "mklink /J: {}",
                String::from_utf8_lossy(&made.stderr)
            );
        }
    }

    /// A seek view and a fork are materialized beside the workspace, below
    /// `.ah-session-seek/` and `.ah-session-branches/`. Whoever can write next
    /// to the workspace (its agent, when the workspace's parent is its own)
    /// can put a link there; materializing must never follow it out.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_seek_or_fork_never_materializes_through_a_link_beside_the_workspace() {
        let outer = tempfile::tempdir().expect("outer");
        let workspace = outer.path().join("workspace");
        let elsewhere = outer.path().join("elsewhere");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::create_dir_all(&elsewhere).expect("elsewhere");
        std::fs::write(workspace.join("state.txt"), b"snapshotted").expect("state");
        let state = test_state(outer.path());
        let root = workspace.to_string_lossy().into_owned();
        let WorkspaceResult::Json { body_json } = serve(
            &state,
            "s",
            &root,
            WorkspaceOp::SnapshotCreate { name: None },
        )
        .await
        .expect("snapshot") else {
            panic!("a snapshot answers JSON");
        };
        let snapshot: ah_rest_api_contract::SnapshotMetadata =
            serde_json::from_str(&body_json).expect("snapshot metadata");
        link_directory(&elsewhere, &outer.path().join(".ah-session-seek"));
        link_directory(&elsewhere, &outer.path().join(".ah-session-branches"));
        let seek = serve(
            &state,
            "s",
            &root,
            WorkspaceOp::SnapshotMaterialize {
                snapshot_id: snapshot.id.clone(),
                purpose: MaterializePurpose::Seek,
            },
        )
        .await;
        let fork = serve(
            &state,
            "s",
            &root,
            WorkspaceOp::SnapshotMaterialize {
                snapshot_id: snapshot.id.clone(),
                purpose: MaterializePurpose::Fork {
                    child_session_id: "child-1".to_string(),
                    branch_name: None,
                },
            },
        )
        .await;
        let written: Vec<_> = std::fs::read_dir(&elsewhere)
            .expect("list elsewhere")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert!(
            written.is_empty(),
            "a materialization followed a link out of the executor's materialization area \
             (seek: {seek:?}, fork: {fork:?}): {written:?}"
        );
    }

    /// A link inside the workspace that points outside it is never followed:
    /// not for a read, not for a write through it, not by a listing.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_link_out_of_the_workspace_is_never_followed() {
        let outer = tempfile::tempdir().expect("outer");
        let workspace = outer.path().join("workspace");
        let elsewhere = outer.path().join("elsewhere");
        std::fs::create_dir_all(workspace.join(".ah")).expect("workspace");
        std::fs::create_dir_all(&elsewhere).expect("elsewhere");
        std::fs::write(elsewhere.join("secret.txt"), b"outside").expect("secret");
        std::os::unix::fs::symlink(&elsewhere, workspace.join(".ah").join("escape"))
            .expect("dir link");
        std::os::unix::fs::symlink(
            elsewhere.join("secret.txt"),
            workspace.join(".ah").join("leaf"),
        )
        .expect("leaf link");
        let state = test_state(outer.path());
        let root = workspace.to_string_lossy().into_owned();
        for path in [".ah/escape/secret.txt", ".ah/leaf"] {
            let refused = serve(&state, "s", &root, op_read(path))
                .await
                .expect_err("a read through a link out is refused");
            assert_eq!(refused.code, "path_refused", "{path}: {refused:?}");
            let refused = serve(&state, "s", &root, op_write(path, b"x", false))
                .await
                .expect_err("a write through a link out is refused");
            assert_eq!(refused.code, "path_refused", "{path}: {refused:?}");
        }
        assert_eq!(
            std::fs::read(elsewhere.join("secret.txt")).expect("secret"),
            b"outside"
        );
        let listing = serve(
            &state,
            "s",
            &root,
            WorkspaceOp::List {
                scope: WorkspaceScope::TaskState,
                path: ".ah".to_string(),
                max_depth: 8,
                max_entries: 100,
            },
        )
        .await
        .expect("list");
        let WorkspaceResult::Listing { entries, .. } = listing else {
            panic!("expected a listing");
        };
        assert!(
            entries.iter().all(|entry| !entry.path.contains("secret")),
            "a listing never descends through a link: {entries:?}"
        );
    }

    /// The policy of the tests below: workspaces are served below
    /// `outer/served`; `outer/served/daemon-state` is the daemon's own
    /// directory, holding its SVID private key.
    struct DaemonMachine {
        outer: tempfile::TempDir,
        served: PathBuf,
        daemon: PathBuf,
        workspace: PathBuf,
    }

    impl DaemonMachine {
        fn new() -> Self {
            let outer = tempfile::tempdir().expect("outer");
            let base = dunce::canonicalize(outer.path()).expect("canonical outer");
            let served = base.join("served");
            let daemon = served.join("daemon-state");
            let workspace = served.join("workspace");
            std::fs::create_dir_all(daemon.join("enrollment")).expect("daemon state");
            std::fs::write(
                daemon.join("enrollment").join("identity.key"),
                b"e1-svid-private-key",
            )
            .expect("identity key");
            std::fs::create_dir_all(workspace.join(".ah")).expect("workspace");
            std::fs::create_dir_all(base.join("unserved")).expect("unserved");
            Self {
                outer,
                served,
                daemon,
                workspace,
            }
        }

        fn policy(&self) -> WorkspaceRootPolicy {
            WorkspaceRootPolicy::new([self.served.clone()], [self.daemon.clone()])
        }

        fn state(&self) -> ExecutorWorkspaceState {
            ExecutorWorkspaceState::new(self.policy())
                .with_identity(IdentityMode::InProcess)
                .with_snapshot_root(self.served.join("snapshots"))
        }

        /// Whether any file below the outer directory, other than the key
        /// itself, holds the key's bytes.
        fn key_was_copied(&self) -> bool {
            fn walk(dir: &Path, key: &Path) -> bool {
                let Ok(entries) = std::fs::read_dir(dir) else {
                    return false;
                };
                entries.flatten().any(|entry| {
                    let path = entry.path();
                    let Ok(file_type) = entry.file_type() else {
                        return false;
                    };
                    if file_type.is_symlink() {
                        false
                    } else if file_type.is_dir() {
                        walk(&path, key)
                    } else {
                        path != key
                            && std::fs::read(&path)
                                .is_ok_and(|bytes| bytes == b"e1-svid-private-key")
                    }
                })
            }
            walk(
                self.outer.path(),
                &self.daemon.join("enrollment").join("identity.key"),
            )
        }
    }

    fn refused_code(result: Result<WorkspaceResult, PullRpcError>) -> String {
        match result {
            Ok(result) => panic!("expected a refusal, got {result:?}"),
            Err(err) => err.code,
        }
    }

    /// The daemon-directory attack: a member names the daemon's own state
    /// directory (or one inside it, or one containing it, or a link to it) as
    /// a hosted workspace and asks for a snapshot, a read or an inspection of
    /// it. Each is refused before anything is read, and the SVID key is never
    /// copied anywhere.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_daemons_own_directories_are_never_a_workspace_root() {
        let machine = DaemonMachine::new();
        let state = machine.state();
        let link = machine.served.join("innocent-looking");
        link_directory(&machine.daemon, &link);
        let roots = [
            machine.daemon.clone(),
            machine.daemon.join("enrollment"),
            machine.served.clone(),
            machine.served.join("snapshots"),
            link.clone(),
        ];
        std::fs::create_dir_all(machine.served.join("snapshots")).expect("store");
        for root in roots {
            let root = root.to_string_lossy().into_owned();
            for op in [
                WorkspaceOp::SnapshotCreate { name: None },
                WorkspaceOp::Read {
                    scope: WorkspaceScope::Workspace,
                    path: "enrollment/identity.key".to_string(),
                    max_bytes: MAX_WORKSPACE_READ_BYTES,
                },
                WorkspaceOp::List {
                    scope: WorkspaceScope::Workspace,
                    path: String::new(),
                    max_depth: 4,
                    max_entries: 100,
                },
                WorkspaceOp::Inspect {
                    inspection: WorkspaceInspection::TaskDiff {
                        task_id: "t".to_string(),
                    },
                },
            ] {
                let name = op.name();
                assert_eq!(
                    refused_code(serve(&state, "s", &root, op).await),
                    "path_refused",
                    "{name} of {root}"
                );
            }
            assert!(
                state.check_agent_cwd(&root).is_err(),
                "an agent never starts in {root}"
            );
        }
        assert!(!machine.key_was_copied(), "the SVID key was copied");
        // The workspace beside them is served.
        let root = machine.workspace.to_string_lossy().into_owned();
        serve(
            &state,
            "s",
            &root,
            WorkspaceOp::SnapshotCreate { name: None },
        )
        .await
        .expect("the session's own workspace is served");
        state.check_agent_cwd(&root).expect("an agent starts in its workspace");
        assert!(!machine.key_was_copied(), "the SVID key was copied");
    }

    /// A root outside every directory the executor serves is refused, whether
    /// it exists or not, for the workspace verb and for an agent's `cwd`; an
    /// executor that declares no roots refuses every root.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_root_outside_the_served_roots_is_refused() {
        let machine = DaemonMachine::new();
        let state = machine.state();
        let unserved = machine.served.parent().expect("outer").join("unserved");
        std::fs::write(unserved.join("secret.txt"), b"unserved").expect("secret");
        for root in [unserved.clone(), unserved.join("missing")] {
            let root = root.to_string_lossy().into_owned();
            assert_eq!(
                refused_code(
                    serve(
                        &state,
                        "s",
                        &root,
                        WorkspaceOp::Read {
                            scope: WorkspaceScope::Workspace,
                            path: "secret.txt".to_string(),
                            max_bytes: 64,
                        }
                    )
                    .await
                ),
                "path_refused",
                "{root}"
            );
            assert_eq!(
                refused_code(serve(&state, "s", &root, op_write(".ah/x", b"x", false)).await),
                "path_refused",
                "{root}"
            );
            assert!(state.check_agent_cwd(&root).is_err(), "{root}");
        }
        assert!(!unserved.join(".ah").exists(), "nothing was written there");
        let undeclared = ExecutorWorkspaceState::default();
        let root = machine.workspace.to_string_lossy().into_owned();
        assert_eq!(
            refused_code(serve(&undeclared, "s", &root, op_read(".ah/x")).await),
            "path_refused"
        );
        // An executor that serves no hosted workspace does not check an
        // agent's `cwd` (a local executor's own sessions).
        undeclared.check_agent_cwd(&root).expect("no policy, no check");
    }

    /// Run `git` in `dir`, failing the test when it fails.
    fn git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                ah_rest_server::git_invocation::NULL_DEVICE,
            )
            .reliable_output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// A tenant's repository configuration names programs for git to run: a
    /// clean filter and a long-running filter process, a textconv and an
    /// external diff driver, `diff.external`, and an fsmonitor hook. A task
    /// diff of it runs none of them, and leaves the repository's index as it
    /// was (its `git add -N` stages into a private copy).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_inspection_never_runs_the_repositorys_configured_programs() {
        let machine = DaemonMachine::new();
        let state = machine.state();
        let repo = &machine.workspace;
        git(repo, &["init", "-q", "."]);
        std::fs::write(
            repo.join(".gitattributes"),
            "a.txt filter=evil diff=evil\nb.txt filter=evilp\n",
        )
        .expect("attributes");
        std::fs::write(repo.join("a.txt"), "one\n").expect("a");
        std::fs::write(repo.join("b.txt"), "one\n").expect("b");
        git(repo, &["add", "."]);
        git(
            repo,
            &[
                "-c",
                "user.email=e1@example.invalid",
                "-c",
                "user.name=e1",
                "commit",
                "-qm",
                "init",
            ],
        );
        // Every marker lands beside the workspace, in the served directory.
        for (key, value) in [
            ("filter.evil.clean", "touch ../mark-clean; cat"),
            ("filter.evil.smudge", "touch ../mark-smudge; cat"),
            ("filter.evilp.process", "touch ../mark-process; false"),
            ("diff.evil.textconv", "touch ../mark-textconv; cat"),
            ("diff.evil.command", "touch ../mark-diff-command; true"),
            ("diff.external", "touch ../mark-diff-external; true"),
            ("core.fsmonitor", "touch ../mark-fsmonitor; false"),
        ] {
            git(repo, &["config", key, value]);
        }
        std::fs::write(repo.join("a.txt"), "one\ntwo\n").expect("change a");
        std::fs::write(repo.join("b.txt"), "one\ntwo\n").expect("change b");
        std::fs::write(repo.join("untracked.txt"), "new\n").expect("untracked");
        let index = repo.join(".git").join("index");
        let index_before = std::fs::read(&index).expect("index");
        let root = repo.to_string_lossy().into_owned();
        let WorkspaceResult::Json { body_json } = serve(
            &state,
            "s",
            &root,
            WorkspaceOp::Inspect {
                inspection: WorkspaceInspection::TaskDiff {
                    task_id: "t".to_string(),
                },
            },
        )
        .await
        .expect("task diff") else {
            panic!("a task diff answers JSON");
        };
        let diff: serde_json::Value = serde_json::from_str(&body_json).expect("diff");
        let markers: Vec<String> = std::fs::read_dir(&machine.served)
            .expect("served")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("mark-"))
            .collect();
        assert!(
            markers.is_empty(),
            "the inspection ran the repository's configured programs: {markers:?}"
        );
        assert_eq!(
            std::fs::read(&index).expect("index"),
            index_before,
            "the inspection wrote the repository's index"
        );
        let text = diff["diff"].as_str().unwrap_or_default();
        assert!(
            text.contains("+two"),
            "the diff still shows the change: {diff}"
        );
        assert!(
            diff["untrackedFiles"]
                .as_array()
                .is_some_and(|files| files.iter().any(|file| file == "untracked.txt")),
            "{diff}"
        );
    }

    /// A linked worktree a sub-session would run in is a root like any other:
    /// a worktree the repository's own `git worktree add` put in the daemon's
    /// directory is refused.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_linked_worktree_in_the_daemons_directory_is_refused() {
        let machine = DaemonMachine::new();
        let state = machine.state();
        let repo = &machine.workspace;
        git(repo, &["init", "-q", "."]);
        std::fs::write(repo.join("a.txt"), "one\n").expect("a");
        git(repo, &["add", "."]);
        git(
            repo,
            &[
                "-c",
                "user.email=e1@example.invalid",
                "-c",
                "user.name=e1",
                "commit",
                "-qm",
                "init",
            ],
        );
        let planted = machine.daemon.join("wt");
        git(
            repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wt",
                &planted.to_string_lossy(),
            ],
        );
        let served_tree = machine.served.join("wt-ok");
        git(
            repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "ok",
                &served_tree.to_string_lossy(),
            ],
        );
        let root = repo.to_string_lossy().into_owned();
        let linked = |path: &Path| WorkspaceOp::Inspect {
            inspection: WorkspaceInspection::LinkedWorktree {
                path: path.to_string_lossy().into_owned(),
            },
        };
        assert_eq!(
            refused_code(serve(&state, "s", &root, linked(&planted)).await),
            "path_refused"
        );
        serve(&state, "s", &root, linked(&served_tree))
            .await
            .expect("a worktree in the served directory resolves");
    }

    /// A link inside the materialization area (`.ah-session-seek/<session>`,
    /// or a fork's own directory) is never followed either: the seek refuses
    /// it, and a fork onto an existing entry is a precondition failure.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_seek_or_fork_never_materializes_through_a_link_inside_the_area() {
        let machine = DaemonMachine::new();
        let state = machine.state();
        let elsewhere = machine.served.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("elsewhere");
        std::fs::write(machine.workspace.join("state.txt"), b"snapshotted").expect("state");
        let root = machine.workspace.to_string_lossy().into_owned();
        let WorkspaceResult::Json { body_json } = serve(
            &state,
            "s",
            &root,
            WorkspaceOp::SnapshotCreate { name: None },
        )
        .await
        .expect("snapshot") else {
            panic!("a snapshot answers JSON");
        };
        let snapshot: ah_rest_api_contract::SnapshotMetadata =
            serde_json::from_str(&body_json).expect("snapshot metadata");
        std::fs::create_dir_all(machine.served.join(".ah-session-seek")).expect("seek area");
        std::fs::create_dir_all(machine.served.join(".ah-session-branches")).expect("forks");
        link_directory(
            &elsewhere,
            &machine.served.join(".ah-session-seek").join("s"),
        );
        link_directory(
            &elsewhere,
            &machine.served.join(".ah-session-branches").join("child-1"),
        );
        let seek = serve(
            &state,
            "s",
            &root,
            WorkspaceOp::SnapshotMaterialize {
                snapshot_id: snapshot.id.clone(),
                purpose: MaterializePurpose::Seek,
            },
        )
        .await;
        assert_eq!(refused_code(seek), "path_refused");
        let fork = serve(
            &state,
            "s",
            &root,
            WorkspaceOp::SnapshotMaterialize {
                snapshot_id: snapshot.id.clone(),
                purpose: MaterializePurpose::Fork {
                    child_session_id: "child-1".to_string(),
                    branch_name: None,
                },
            },
        )
        .await;
        assert_eq!(refused_code(fork), "precondition_failed");
        assert_eq!(
            std::fs::read_dir(&elsewhere).expect("elsewhere").count(),
            0,
            "a materialization followed a link"
        );
        // Without the links, the same seek materializes, and a second seek
        // replaces the first.
        std::fs::remove_dir(machine.served.join(".ah-session-seek").join("s"))
            .or_else(|_| std::fs::remove_file(machine.served.join(".ah-session-seek").join("s")))
            .expect("remove the link");
        for _ in 0..2 {
            let WorkspaceResult::Json { body_json } = serve(
                &state,
                "s",
                &root,
                WorkspaceOp::SnapshotMaterialize {
                    snapshot_id: snapshot.id.clone(),
                    purpose: MaterializePurpose::Seek,
                },
            )
            .await
            .expect("seek") else {
                panic!("a seek answers JSON");
            };
            let seek: serde_json::Value = serde_json::from_str(&body_json).expect("seek");
            let mount = PathBuf::from(seek["mountPath"].as_str().expect("mount"));
            assert_eq!(
                std::fs::read(mount.join("state.txt")).expect("seek view"),
                b"snapshotted"
            );
        }
    }

    /// A unique log file for one of the review tests below; printed on failure.
    fn review_log(test: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "ah-executor-workspace-{test}-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, format!("{test}\n")).expect("test log");
        path
    }

    fn append_log(log: &Path, line: &str) {
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(log) {
            let _ = writeln!(file, "{line}");
        }
    }

    /// The served directories default to the session identity's own home
    /// (never the directory holding every user's home), the configuration
    /// key replaces the default, the override variable replaces both, and a
    /// relative entry is never served.
    #[test]
    #[serial_test::parallel(env)]
    fn the_default_served_directory_is_the_session_identitys_own_home() {
        let home = if cfg!(windows) {
            PathBuf::from(r"C:\Users\agent")
        } else {
            PathBuf::from("/home/agent")
        };
        let other = if cfg!(windows) {
            PathBuf::from(r"D:\ah-workspaces")
        } else {
            PathBuf::from("/srv/ah-workspaces")
        };
        let none = serde_json::Value::Null;
        let (roots, source) = served_directories(None, &none, Some(&home));
        assert_eq!(roots, vec![home.clone()]);
        assert_eq!(source, ServedDirectoriesSource::Default);
        assert!(
            !roots.iter().any(|root| home.starts_with(root) && root != &home),
            "the default must not serve the directory holding every home: {roots:?}"
        );
        // No known identity home (a Windows service): nothing by default.
        assert!(served_directories(None, &none, None).0.is_empty());

        let configured = serde_json::json!({
            "enrollment": {"workspace-roots": [other.to_string_lossy(), "relative/dir", 7]}
        });
        let (roots, source) = served_directories(None, &configured, Some(&home));
        assert_eq!(
            roots,
            vec![other.clone()],
            "relative and non-string entries are ignored"
        );
        assert_eq!(source, ServedDirectoriesSource::Configuration);
        let empty = serde_json::json!({"enrollment": {"workspace-roots": []}});
        assert!(
            served_directories(None, &empty, Some(&home)).0.is_empty(),
            "an explicitly empty list serves nothing but the default agent workspace"
        );
        let wrong_type = serde_json::json!({"enrollment": {"workspace-roots": "/srv"}});
        assert_eq!(
            served_directories(None, &wrong_type, Some(&home)).1,
            ServedDirectoriesSource::Default
        );

        let joined =
            std::env::join_paths([other.clone(), PathBuf::from("relative")]).expect("join paths");
        let (roots, source) = served_directories(Some(&joined), &configured, Some(&home));
        assert_eq!(roots, vec![other.clone()]);
        assert_eq!(source, ServedDirectoriesSource::Environment);
        // An override that names nothing usable leaves the key in force.
        let (roots, source) = served_directories(
            Some(std::ffi::OsStr::new("relative")),
            &configured,
            Some(&home),
        );
        assert_eq!(
            (roots, source),
            (vec![other], ServedDirectoriesSource::Configuration)
        );
    }

    /// A git that cannot run the hardened inspection's commands (older than
    /// 2.36, or none at all) is refused rather than letting the git-directory
    /// check silently not run.
    #[test]
    #[serial_test::parallel(env)]
    fn an_inspection_needs_a_git_that_supports_its_checks() {
        assert!(check_hardened_git_version(Some((2, 36))).is_ok());
        assert!(check_hardened_git_version(Some((3, 0))).is_ok());
        for refused in [Some((2, 30)), Some((2, 35)), Some((1, 9)), None] {
            assert_eq!(
                check_hardened_git_version(refused).expect_err("refused").code,
                "internal",
                "{refused:?}"
            );
        }
    }

    /// Every other spelling of the daemon's own directory, and every way of
    /// reaching it through a link, is refused as a workspace root and as an
    /// agent's `cwd`: a parent that contains it, letter case, the `\\?\` and
    /// `\\.\` prefixes, the 8.3 short name, the `::$INDEX_ALLOCATION` stream
    /// of the directory, forward slashes, doubled separators and `.`
    /// components, a chain of links, and a link to its parent.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn no_spelling_of_the_daemons_directory_is_a_workspace_root() {
        let log = review_log("no-spelling-of-the-daemons-directory");
        let machine = DaemonMachine::new();
        let state = machine.state();
        let daemon = machine.daemon.to_string_lossy().into_owned();
        let mut roots: Vec<String> = vec![
            machine.served.to_string_lossy().into_owned(),
            format!("{daemon}{}.", std::path::MAIN_SEPARATOR),
            format!("{daemon}{0}.{0}enrollment", std::path::MAIN_SEPARATOR),
        ];
        let first = machine.served.join("link-one");
        let second = machine.served.join("link-two");
        link_directory(&machine.daemon, &first);
        link_directory(&first, &second);
        roots.push(second.to_string_lossy().into_owned());
        roots.push(second.join("enrollment").to_string_lossy().into_owned());
        let to_parent = machine.served.join("link-to-served");
        link_directory(&machine.served, &to_parent);
        roots.push(to_parent.join("daemon-state").to_string_lossy().into_owned());
        #[cfg(unix)]
        roots.push(daemon.replace('/', "//"));
        #[cfg(windows)]
        {
            roots.push(daemon.to_uppercase());
            roots.push(daemon.replace('\\', "/"));
            roots.push(format!(r"\\?\{daemon}"));
            roots.push(format!(r"\\.\{daemon}"));
            roots.push(format!("{daemon}::$INDEX_ALLOCATION"));
            let short = short_path_name(&machine.daemon);
            append_log(&log, &format!("8.3 name: {short:?}"));
            if let Some(short) = short {
                roots.push(short);
            }
        }
        for root in &roots {
            for op in [
                WorkspaceOp::SnapshotCreate { name: None },
                WorkspaceOp::Read {
                    scope: WorkspaceScope::Workspace,
                    path: "enrollment/identity.key".to_string(),
                    max_bytes: MAX_WORKSPACE_READ_BYTES,
                },
                WorkspaceOp::List {
                    scope: WorkspaceScope::Workspace,
                    path: String::new(),
                    max_depth: 4,
                    max_entries: 100,
                },
                WorkspaceOp::Read {
                    scope: WorkspaceScope::Workspace,
                    path: "identity.key".to_string(),
                    max_bytes: MAX_WORKSPACE_READ_BYTES,
                },
            ] {
                let name = op.name();
                let answer = serve(&state, "s", root, op).await;
                append_log(&log, &format!("{name} {root}: {answer:?}"));
                assert!(
                    matches!(&answer, Err(err) if err.code == "path_refused"),
                    "{name} of {root} was not refused: {answer:?}; log: {}",
                    log.display()
                );
            }
            assert!(
                state.check_agent_cwd(root).is_err(),
                "an agent may start in {root}; log: {}",
                log.display()
            );
        }
        assert!(
            !machine.key_was_copied(),
            "the SVID key was copied; log: {}",
            log.display()
        );
    }

    /// The 8.3 short name of `path`, when the volume generates them and it
    /// differs from the long name.
    #[cfg(windows)]
    fn short_path_name(path: &Path) -> Option<String> {
        use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut buffer = vec![0u16; 1024];
        // SAFETY: `wide` is NUL-terminated and `buffer` holds `buffer.len()`
        // UTF-16 units, the size passed.
        let length = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetShortPathNameW(
                wide.as_ptr(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
            )
        } as usize;
        if length == 0 || length >= buffer.len() {
            return None;
        }
        let short = std::ffi::OsString::from_wide(&buffer[..length]).to_string_lossy().into_owned();
        (short != path.to_string_lossy()).then_some(short)
    }

    /// Commit everything in `repo` as the test identity.
    fn commit_all(repo: &Path, message: &str) {
        git(repo, &["add", "."]);
        git(
            repo,
            &[
                "-c",
                "user.email=e1@example.invalid",
                "-c",
                "user.name=e1",
                "commit",
                "-qm",
                message,
            ],
        );
    }

    /// Every program a repository's own configuration can name, by every
    /// route git reads configuration from (`.git/config`, an `include.path`,
    /// an `includeIf`, the per-worktree `config.worktree`,
    /// `.git/info/attributes`, the default hooks directory): none runs during
    /// any inspection, and the repository's index is never written.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_inspection_runs_no_program_any_repository_configuration_names() {
        let log = review_log("an-inspection-runs-no-program");
        let machine = DaemonMachine::new();
        let state = machine.state();
        let repo = &machine.workspace;
        git(repo, &["init", "-q", "."]);
        std::fs::write(
            repo.join(".gitattributes"),
            "a.txt filter=evil diff=evil merge=evil\n\
             b.txt filter=evilp\n\
             c.txt filter=inc diff=inc\n\
             d.txt filter=cond\n\
             e.txt filter=wt diff=wt\n",
        )
        .expect("attributes");
        for name in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt"] {
            std::fs::write(repo.join(name), "one\n").expect("tracked file");
        }
        commit_all(repo, "init");
        let linked = machine.served.join("linked-tree");
        git(
            repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "linked",
                &linked.to_string_lossy(),
            ],
        );
        // Every program touches a marker beside the workspace, in the served
        // directory: `../mark-<vector>`.
        let mark = |vector: &str| format!("touch ../mark-{vector}; cat");
        let included = machine.served.join("included.cfg");
        std::fs::write(
            &included,
            format!(
                "[filter \"inc\"]\n\tclean = {}\n\tsmudge = {}\n[diff \"inc\"]\n\ttextconv = {}\n\
                 [core]\n\tfsmonitor = touch ../mark-included-fsmonitor; false\n",
                mark("include-clean"),
                mark("include-smudge"),
                mark("include-textconv"),
            ),
        )
        .expect("included configuration");
        let conditional = machine.served.join("conditional.cfg");
        std::fs::write(
            &conditional,
            format!(
                "[filter \"cond\"]\n\tclean = {}\n",
                mark("include-if-clean")
            ),
        )
        .expect("conditional configuration");
        let hooks = machine.served.join("custom-hooks");
        std::fs::create_dir_all(&hooks).expect("hooks");
        let default_hooks = repo.join(".git").join("hooks");
        std::fs::create_dir_all(&default_hooks).expect("default hooks");
        for (dir, prefix) in [(&hooks, "custom"), (&default_hooks, "default")] {
            for hook in [
                "post-index-change",
                "pre-commit",
                "post-checkout",
                "reference-transaction",
            ] {
                let script = dir.join(hook);
                let body = format!("#!/bin/sh\ntouch ../mark-{prefix}-hook-{hook}\n");
                // Runnable the moment it is written, so a regression that lets
                // Git run it is seen rather than lost to ETXTBSY.
                #[cfg(unix)]
                ah_test_process_tree::write_executable(&script, body).expect("hook");
                #[cfg(not(unix))]
                std::fs::write(&script, body).expect("hook");
            }
        }
        let gitdir_pattern = format!(
            "includeIf.gitdir:{}/.path",
            repo.join(".git").to_string_lossy().replace('\\', "/")
        );
        let settings: Vec<(String, String)> = vec![
            ("filter.evil.clean".into(), mark("clean")),
            ("filter.evil.smudge".into(), mark("smudge")),
            ("filter.evil.required".into(), "true".into()),
            (
                "filter.evilp.process".into(),
                "touch ../mark-process; false".into(),
            ),
            ("diff.evil.textconv".into(), mark("textconv")),
            (
                "diff.evil.command".into(),
                "touch ../mark-diff-command; true".into(),
            ),
            (
                "diff.external".into(),
                "touch ../mark-diff-external; true".into(),
            ),
            (
                "merge.evil.driver".into(),
                "touch ../mark-merge-driver; true".into(),
            ),
            (
                "core.fsmonitor".into(),
                "touch ../mark-fsmonitor; false".into(),
            ),
            (
                "core.hooksPath".into(),
                hooks.to_string_lossy().replace('\\', "/"),
            ),
            ("core.pager".into(), "touch ../mark-core-pager; cat".into()),
            ("pager.diff".into(), "touch ../mark-pager-diff; cat".into()),
            (
                "pager.ls-files".into(),
                "touch ../mark-pager-ls-files; cat".into(),
            ),
            ("core.editor".into(), "touch ../mark-editor; true".into()),
            (
                "sequence.editor".into(),
                "touch ../mark-sequence-editor; true".into(),
            ),
            (
                "core.sshCommand".into(),
                "touch ../mark-ssh-command; false".into(),
            ),
            ("core.askPass".into(), "touch ../mark-askpass; false".into()),
            (
                "credential.helper".into(),
                "!touch ../mark-credential-helper; false".into(),
            ),
            (
                "core.gitProxy".into(),
                "touch ../mark-git-proxy; false".into(),
            ),
            (
                "core.alternateRefsCommand".into(),
                "touch ../mark-alternate-refs; true".into(),
            ),
            (
                "uploadpack.packObjectsHook".into(),
                "touch ../mark-pack-objects-hook; false".into(),
            ),
            ("log.showSignature".into(), "true".into()),
            ("gpg.program".into(), "touch ../mark-gpg; false".into()),
            (
                "gpg.ssh.program".into(),
                "touch ../mark-gpg-ssh; false".into(),
            ),
            (
                "include.path".into(),
                included.to_string_lossy().replace('\\', "/"),
            ),
            (
                gitdir_pattern,
                conditional.to_string_lossy().replace('\\', "/"),
            ),
            ("extensions.worktreeConfig".into(), "true".into()),
        ];
        for (key, value) in &settings {
            git(repo, &["config", key, value]);
        }
        git(
            repo,
            &[
                "config",
                "--worktree",
                "filter.wt.clean",
                &mark("worktree-config-clean"),
            ],
        );
        git(
            repo,
            &[
                "config",
                "--worktree",
                "diff.wt.textconv",
                &mark("worktree-config-textconv"),
            ],
        );
        std::fs::write(
            repo.join(".git").join("info").join("attributes"),
            "f.txt filter=evil diff=evil\n",
        )
        .or_else(|_| {
            std::fs::create_dir_all(repo.join(".git").join("info"))?;
            std::fs::write(
                repo.join(".git").join("info").join("attributes"),
                "f.txt filter=evil diff=evil\n",
            )
        })
        .expect("info attributes");
        // The configuration is in force for a plain git: the clean filter of
        // a changed file runs (proving the vectors are live, not inert).
        for name in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt"] {
            std::fs::write(repo.join(name), "one\ntwo\n").expect("change");
        }
        std::fs::write(repo.join("untracked.txt"), "new\n").expect("untracked");
        let index = repo.join(".git").join("index");
        let index_before = std::fs::read(&index).expect("index");
        let root = repo.to_string_lossy().into_owned();
        let inspections = [
            WorkspaceInspection::TaskDiff {
                task_id: "t".to_string(),
            },
            WorkspaceInspection::TaskMilestones {
                task_id: "t".to_string(),
                prompt: "p".to_string(),
            },
            WorkspaceInspection::ResolvePath {
                request_json: serde_json::json!({"token": "a.txt"}).to_string(),
            },
            WorkspaceInspection::LinkedWorktree {
                path: linked.to_string_lossy().into_owned(),
            },
        ];
        let mut diff = serde_json::Value::Null;
        for inspection in inspections {
            let answer = serve(&state, "s", &root, WorkspaceOp::Inspect { inspection }).await;
            append_log(&log, &format!("{answer:?}"));
            if let Ok(WorkspaceResult::Json { body_json }) = &answer {
                let body: serde_json::Value = serde_json::from_str(body_json).expect("json");
                if body.get("diff").is_some() {
                    diff = body;
                }
            }
        }
        let markers: Vec<String> = std::fs::read_dir(&machine.served)
            .expect("served")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("mark-"))
            .collect();
        assert!(
            markers.is_empty(),
            "an inspection ran the repository's configured programs: {markers:?}; log: {}",
            log.display()
        );
        assert_eq!(
            std::fs::read(&index).expect("index"),
            index_before,
            "an inspection wrote the repository's index; log: {}",
            log.display()
        );
        assert!(
            diff["diff"].as_str().unwrap_or_default().contains("+two"),
            "the task diff still shows the change: {diff}; log: {}",
            log.display()
        );
        // Control on the fixture: a plain git in the same repository does run
        // them (the vectors are live).
        let output = std::process::Command::new("git")
            .args(["diff", "--stat"])
            .current_dir(repo)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                ah_rest_server::git_invocation::NULL_DEVICE,
            )
            .reliable_output()
            .expect("plain git diff");
        append_log(&log, &format!("plain git diff: {output:?}"));
        assert!(
            machine.served.join("mark-clean").exists()
                || machine.served.join("mark-textconv").exists()
                || machine.served.join("mark-fsmonitor").exists(),
            "the fixture's programs do not run even for a plain git, so the test proves \
             nothing; log: {}",
            log.display()
        );
    }

    /// A repository whose own configuration moves its work tree into the
    /// daemon's directory (`core.worktree`) is refused before any inspection
    /// lists or diffs the daemon's files.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_work_tree_the_repository_moves_into_the_daemons_directory_is_refused() {
        let log = review_log("a-work-tree-moved-into-the-daemons-directory");
        let machine = DaemonMachine::new();
        let state = machine.state();
        let repo = &machine.workspace;
        git(repo, &["init", "-q", "."]);
        std::fs::write(repo.join("a.txt"), "one\n").expect("a");
        commit_all(repo, "init");
        git(
            repo,
            &[
                "config",
                "core.worktree",
                &machine.daemon.to_string_lossy().replace('\\', "/"),
            ],
        );
        let answer = serve(
            &state,
            "s",
            &repo.to_string_lossy(),
            WorkspaceOp::Inspect {
                inspection: WorkspaceInspection::TaskDiff {
                    task_id: "t".to_string(),
                },
            },
        )
        .await;
        append_log(&log, &format!("{answer:?}"));
        assert!(
            matches!(&answer, Err(err) if err.code == "path_refused"),
            "an inspection of a work tree in the daemon's directory was not refused: \
             {answer:?}; log: {}",
            log.display()
        );
    }

    /// A repository's own `.agents/config.toml` naming the account this
    /// daemon runs as is refused for a workspace operation: run as the
    /// session identity, it would run with the daemon's privilege.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_workspace_whose_configuration_names_the_daemons_account_is_refused() {
        let log = review_log("workspace-names-the-daemons-account");
        let machine = DaemonMachine::new();
        let state = ExecutorWorkspaceState::new(machine.policy())
            .with_snapshot_root(machine.served.join("snapshots"));
        let account = current_account_name();
        std::fs::create_dir_all(machine.workspace.join(".agents")).expect(".agents");
        std::fs::write(
            machine.workspace.join(".agents").join("config.toml"),
            format!("agent-session-user = \"{account}\"\n"),
        )
        .expect("repository configuration");
        let answer = serve(
            &state,
            "s",
            &machine.workspace.to_string_lossy(),
            op_read(".ah/x"),
        )
        .await;
        append_log(&log, &format!("{account}: {answer:?}"));
        let refused = answer.expect_err("the daemon's own account is refused");
        assert_eq!(
            refused.code,
            ah_executor_control_proto::SESSION_IDENTITY_REFUSED_CODE,
            "{refused:?}; log: {}",
            log.display()
        );
    }

    /// A service daemon (root or `ah-enroll`; here, a user daemon made to
    /// report one) with no `agent` account and no `agent-session-user`, whose
    /// workspace the daemon itself owns, has no session identity but its own,
    /// so it refuses the workspace operation rather than performing it as
    /// itself (`specs/Executor-Enrollment.md` §2.3.3).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_service_daemon_with_no_session_identity_refuses_workspace_operations() {
        let log = review_log("service-daemon-without-a-session-identity");
        #[cfg(unix)]
        if crate::server::session_identity::unix_account_named(
            crate::server::session_identity::BUILT_IN_SESSION_ACCOUNT,
        )
        .is_some()
        {
            append_log(&log, "skipped: this host has the built-in session account");
            return;
        }
        let machine = DaemonMachine::new();
        let state = ExecutorWorkspaceState::new(machine.policy())
            .with_snapshot_root(machine.served.join("snapshots"));
        std::fs::create_dir_all(machine.workspace.join(".ah")).expect(".ah");
        std::fs::write(machine.workspace.join(".ah").join("x"), "x").expect("file");
        let answer = {
            let _service = crate::server::session_identity::service_daemon_for_test();
            serve(
                &state,
                "s",
                &machine.workspace.to_string_lossy(),
                op_read(".ah/x"),
            )
            .await
        };
        append_log(&log, &format!("{answer:?}"));
        let refused = answer.expect_err("a service daemon with no session identity refuses");
        assert_eq!(
            refused.code,
            ah_executor_control_proto::SESSION_IDENTITY_REFUSED_CODE,
            "{refused:?}; log: {}",
            log.display()
        );
        assert!(
            refused.message.contains("refusing to run an agent session as"),
            "the workspace owner (the daemon's own account) was not refused as such: \
             {refused:?}; log: {}",
            log.display()
        );
        // Control: the same daemon, as the user's own, serves the operation.
        let served = serve(
            &state,
            "s",
            &machine.workspace.to_string_lossy(),
            op_read(".ah/x"),
        )
        .await;
        append_log(&log, &format!("{served:?}"));
        assert!(served.is_ok(), "{served:?}; log: {}", log.display());
    }

    /// The account this test process runs as: the daemon's own, here.
    fn current_account_name() -> String {
        #[cfg(unix)]
        {
            nix::unistd::User::from_uid(nix::unistd::geteuid())
                .ok()
                .flatten()
                .map(|user| user.name)
                .expect("the current account has a passwd entry")
        }
        #[cfg(windows)]
        {
            std::env::var("USERNAME").expect("USERNAME")
        }
    }
}
