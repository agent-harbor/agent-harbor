// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Git-based filesystem snapshot provider for Agent Harbor.
//!
//! This provider implements filesystem snapshots using Git's native capabilities,
//! providing a portable fallback for environments without native CoW filesystems
//! like ZFS or Btrfs. It uses shadow repositories with object sharing and
//! git worktrees for efficient workspace management.

use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, Result, SnapshotFileScope,
    SnapshotOptions, SnapshotPresence, SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::{Arc, Mutex};
use tracing::debug;

/// Fully resolve `path` into a form that a `git` subprocess can consume.
///
/// `std::fs::canonicalize` on Windows returns the *verbatim* (extended-length)
/// spelling `\\?\C:\...`. That prefix is a Win32 API escape hatch, not part of
/// the path, and Git — which does its own path normalization in
/// `compat/mingw.c` before handing paths to the CRT — does not understand it.
/// Feeding a verbatim path to `GIT_OBJECT_DIRECTORY` makes every object lookup
/// in that directory miss, which surfaces as
/// `fatal: failed to unpack tree object <sha>` from `git read-tree`.
///
/// `dunce::canonicalize` performs the identical resolution (it calls
/// `std::fs::canonicalize` internally) and then strips the `\\?\` prefix
/// whenever the result is still a valid ordinary Win32 path — which is the case
/// for every path Agent Harbor manages. On non-Windows targets it is a
/// re-export of `std::fs::canonicalize`, so behavior there is unchanged.
///
/// Every path that reaches a `git` argument, a `GIT_*` environment variable, or
/// the `objects/info/alternates` file must go through this function rather than
/// `std::fs::canonicalize`.
///
/// See <https://github.com/git-for-windows/git/blob/main/compat/mingw.c> for
/// Git's Windows path handling.
fn canonicalize_for_git(path: impl AsRef<Path>) -> std::io::Result<PathBuf> {
    dunce::canonicalize(path)
}

const MAX_SNAPSHOT_STAGING_ATTEMPTS: usize = 3;
const GIT_REPOSITORY_ENVIRONMENT: [&str; 8] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_DIR",
    "GIT_INDEX_FILE",
    "GIT_NAMESPACE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_QUARANTINE_PATH",
    "GIT_WORK_TREE",
];

/// Git-based snapshot provider implementation.
pub struct GitProvider {
    /// Base directory for shadow repositories (defaults to ~/.cache/ah/git-shadows)
    shadow_repo_dir: PathBuf,
    /// Base directory for worktrees (defaults to ~/.cache/ah/git-worktrees)
    worktree_dir: PathBuf,
    /// Whether to include untracked files in snapshots (defaults to false)
    include_untracked: bool,
    /// Tracks readonly mounts so we can release them on cleanup.
    readonly_mounts: Arc<Mutex<Vec<ReadonlyMount>>>,
    /// Per-repository locks for Git commands that mutate `.git/worktrees`.
    ///
    /// Git stores worktree metadata in the common repository directory and
    /// `git worktree add/remove/prune` are not safe to run concurrently against
    /// the same repository. Keep the lock scoped to those metadata mutations so
    /// different repositories can still be prepared in parallel.
    repo_locks: Arc<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>>,
}

#[derive(Clone, Debug)]
struct ReadonlyMount {
    path: PathBuf,
    shadow_repo: PathBuf,
}

#[derive(Debug)]
struct GitStagingFailure {
    step: GitStagingStep,
    kind: GitStagingFailureKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GitStagingStep {
    CreateIndex,
    ReadTree,
    Add,
    WriteTree,
}

impl GitStagingStep {
    fn failure_context(self) -> &'static str {
        match self {
            Self::CreateIndex => "Failed to create temp index directory",
            Self::ReadTree => "Failed to initialize index",
            Self::Add => "Failed to stage changes for snapshot",
            Self::WriteTree => "Failed to write tree from index",
        }
    }
}

#[derive(Debug)]
enum GitStagingFailureKind {
    Io(std::io::Error),
    Command { status: ExitStatus, stderr: Vec<u8> },
}

impl GitStagingFailure {
    fn io(step: GitStagingStep, error: std::io::Error) -> Self {
        Self {
            step,
            kind: GitStagingFailureKind::Io(error),
        }
    }

    fn command(step: GitStagingStep, output: Output) -> Self {
        Self {
            step,
            kind: GitStagingFailureKind::Command {
                status: output.status,
                stderr: output.stderr,
            },
        }
    }

    fn is_transient_concurrent_file_failure(&self) -> bool {
        let GitStagingFailureKind::Command { status, stderr } = &self.kind else {
            return false;
        };

        self.step == GitStagingStep::Add
            && (git_status_is_sigbus(status) || git_stderr_is_transient_file_race(stderr))
    }

    fn into_provider_error(self) -> ah_fs_snapshots_traits::Error {
        ah_fs_snapshots_traits::Error::provider(self.to_string())
    }
}

impl std::fmt::Display for GitStagingFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let context = self.step.failure_context();
        match &self.kind {
            GitStagingFailureKind::Io(error) => write!(formatter, "{context}: {error}"),
            GitStagingFailureKind::Command { status, stderr } => {
                let stderr = String::from_utf8_lossy(stderr);
                let stderr = stderr.trim();
                if stderr.is_empty() {
                    write!(formatter, "{context}: git exited with {status}")
                } else {
                    write!(formatter, "{context}: {stderr} (git exited with {status})")
                }
            }
        }
    }
}

fn git_status_is_sigbus(status: &ExitStatus) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;

        status.signal() == Some(libc::SIGBUS)
    }

    #[cfg(not(unix))]
    {
        let _ = status;
        false
    }
}

fn git_stderr_is_transient_file_race(stderr: &[u8]) -> bool {
    String::from_utf8_lossy(stderr).lines().any(|line| {
        let line = line.trim().to_ascii_lowercase();
        let Some(diagnostic) =
            line.strip_prefix("error: ").or_else(|| line.strip_prefix("fatal: "))
        else {
            return false;
        };

        diagnostic.starts_with("short read while indexing ")
            || diagnostic.starts_with("unable to write repeatedly vanishing file ")
            || (diagnostic.ends_with(": no such file or directory")
                && (diagnostic.starts_with("open(\"")
                    || diagnostic.starts_with("readlink(\"")
                    || diagnostic.starts_with("unable to stat '")))
    })
}

fn retry_snapshot_staging<F>(mut stage_once: F) -> std::result::Result<String, GitStagingFailure>
where
    F: FnMut() -> std::result::Result<String, GitStagingFailure>,
{
    for attempt in 1..=MAX_SNAPSHOT_STAGING_ATTEMPTS {
        match stage_once() {
            Ok(tree_hash) => return Ok(tree_hash),
            Err(error)
                if attempt < MAX_SNAPSHOT_STAGING_ATTEMPTS
                    && error.is_transient_concurrent_file_failure() =>
            {
                debug!(
                    attempt,
                    max_attempts = MAX_SNAPSHOT_STAGING_ATTEMPTS,
                    error = %error,
                    "Retrying Git snapshot staging after a concurrent file failure"
                );
            }
            Err(error) => return Err(error),
        }
    }

    unreachable!("the bounded Git snapshot staging loop always returns")
}

/// Resolve the user cache directory, giving env-var overrides priority over
/// `dirs::cache_dir()`.
///
/// `dirs::cache_dir()` on Windows consults
/// `SHGetKnownFolderPath(FOLDERID_LocalAppData)` — a registry read that is not
/// overridden when a caller sets `LOCALAPPDATA` in the child's environment.
/// The `ah-cli/src/task.rs` integration tests set `LOCALAPPDATA` (and
/// `XDG_CACHE_HOME` on unix) to isolate git-worktree / git-shadow output into
/// a per-test tempdir; without this shim the isolation silently pointed at
/// the developer's real `C:\Users\<user>\AppData\Local\ah\git-worktrees\`,
/// polluting host state and — because the tests then `read_dir` their own
/// tempdir path expecting to find the worktree — failing with
/// `The system cannot find the path specified. (os error 3)`.
///
/// Precedence:
/// 1. `AH_CACHE_HOME`   — the workspace-specific escape hatch used by tests
///    that want to redirect just Agent-Harbor caches without touching
///    OS-wide cache-dir semantics.
/// 2. `LOCALAPPDATA` (Windows) / `XDG_CACHE_HOME` (Linux and other Unix) —
///    the platform env overrides that `dirs::cache_dir()` uses on Unix but
///    NOT on Windows.
/// 3. `dirs::cache_dir()`.
/// 4. `/tmp` fallback.
///
/// Mirrors the pattern in `crates/ah-core/src/server_lifecycle.rs::pid_file_dir`.
fn cache_dir_env_first() -> PathBuf {
    if let Some(dir) = std::env::var_os("AH_CACHE_HOME") {
        let path = PathBuf::from(dir);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local_appdata) = std::env::var_os("LOCALAPPDATA") {
            let path = PathBuf::from(local_appdata);
            if !path.as_os_str().is_empty() {
                return path;
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
            let path = PathBuf::from(xdg);
            if !path.as_os_str().is_empty() {
                return path;
            }
        }
    }
    dirs::cache_dir().unwrap_or_else(|| PathBuf::from("/tmp"))
}

impl GitProvider {
    fn git_runtime_config_args() -> [&'static str; 4] {
        ["-c", "gc.auto=0", "-c", "maintenance.auto=false"]
    }

    fn git_command() -> Command {
        let mut command = Command::new("git");
        // `git add` and `git worktree add` read the repository's configuration,
        // whose filters and hooks are the repository's code.
        ah_proc_contain::server_secrets::scrub_std(&mut command);
        // Snapshot operations are request-path work. Disable Git's automatic
        // background maintenance so provider calls do not leave detached helper
        // processes behind after the caller has completed.
        //
        // Git config reference:
        // https://git-scm.com/docs/git-config#Documentation/git-config.txt-gcauto
        // https://git-scm.com/docs/git-config#Documentation/git-config.txt-maintenanceauto
        command.args(Self::git_runtime_config_args());
        command.env("GIT_TERMINAL_PROMPT", "0");
        // A snapshot provider must discover repositories from its explicit
        // current directory. Inherited Git plumbing variables can otherwise
        // redirect an index or object write into a caller's temporary object
        // quarantine and leave a returned snapshot dependent on that state.
        for variable in GIT_REPOSITORY_ENVIRONMENT {
            command.env_remove(variable);
        }
        command
    }

    /// Create a new Git provider with default configuration.
    pub fn new() -> Self {
        let cache_root = cache_dir_env_first();
        Self {
            shadow_repo_dir: cache_root.join("ah").join("git-shadows"),
            worktree_dir: cache_root.join("ah").join("git-worktrees"),
            include_untracked: false,
            readonly_mounts: Arc::new(Mutex::new(Vec::new())),
            repo_locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Create a new Git provider with custom configuration.
    pub fn with_config(
        shadow_repo_dir: PathBuf,
        worktree_dir: PathBuf,
        include_untracked: bool,
    ) -> Self {
        Self {
            shadow_repo_dir,
            worktree_dir,
            include_untracked,
            readonly_mounts: Arc::new(Mutex::new(Vec::new())),
            repo_locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Whether `path` lies in one of this provider's worktrees or shadow
    /// repositories. Their Git metadata is the primary repository's or a shadow
    /// repository's, elsewhere under the cache or the home directory.
    pub fn owns_path(&self, path: &Path) -> bool {
        let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        [&self.worktree_dir, &self.shadow_repo_dir]
            .into_iter()
            .any(|dir| path.starts_with(dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())))
    }

    /// Check if Git is available on this system.
    fn git_available() -> bool {
        Self::git_version_output().is_some_and(|output| output.status.success())
    }

    /// `git --version`, bounded: a `git` wrapper that never answers is killed
    /// (with its process group) and treated as unavailable, with a warning.
    fn git_version_output() -> Option<std::process::Output> {
        let mut command = Self::git_command();
        command.arg("--version");
        match ah_proc_contain::bounded_output::probe_output(
            command,
            ah_proc_contain::bounded_output::VERSION_PROBE_TIMEOUT,
        ) {
            Ok(output) => Some(output),
            Err(error) => {
                if !error.is_not_found() {
                    tracing::warn!(error = %error, "git version probe failed");
                }
                None
            }
        }
    }

    /// Check if the given path is a Git repository.
    fn is_git_repo(path: &Path) -> bool {
        Self::git_command()
            .args(["-C", &path.to_string_lossy(), "rev-parse", "--git-dir"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    /// Get the path to the shadow repository for a given primary repository.
    fn shadow_repo_path(&self, primary_repo: &Path) -> PathBuf {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut hasher = DefaultHasher::new();
        primary_repo
            .canonicalize()
            .unwrap_or_else(|_| primary_repo.to_path_buf())
            .hash(&mut hasher);
        let hash = hasher.finish();

        self.shadow_repo_dir.join(format!("{:x}", hash))
    }

    /// Get the path for a worktree for a given session and branch.
    fn worktree_path(&self, session_id: &str, branch_id: &str) -> PathBuf {
        self.worktree_dir.join(format!("{}_{}", session_id, branch_id))
    }

    fn managed_worktree_path_from_token(&self, token: &str, token_kind: &str) -> Result<PathBuf> {
        let (session_id, branch_name) = Self::parse_managed_worktree_token(token, token_kind)?;
        Ok(self.worktree_path(session_id, branch_name))
    }

    fn snapshot_cleanup_token(
        shadow_repo: &Path,
        snapshot_ref_id: &str,
        commit_hash: &str,
    ) -> Result<String> {
        let shadow_key =
            shadow_repo.file_name().and_then(|name| name.to_str()).ok_or_else(|| {
                ah_fs_snapshots_traits::Error::provider("Invalid Git shadow repository name")
            })?;
        Self::validate_snapshot_cleanup_component(
            "Git snapshot cleanup token",
            "shadow_key",
            shadow_key,
        )?;
        Self::validate_snapshot_cleanup_component(
            "Git snapshot cleanup token",
            "snapshot_ref_id",
            snapshot_ref_id,
        )?;
        Self::validate_commit_hash("Git snapshot cleanup token", commit_hash)?;
        Ok(format!(
            "git:snapshot:{shadow_key}:{snapshot_ref_id}:{commit_hash}"
        ))
    }

    fn parse_snapshot_cleanup_token(token: &str) -> Result<(&str, &str, &str)> {
        let parts: Vec<&str> = token.split(':').collect();
        if parts.len() != 5 || parts[0] != "git" || parts[1] != "snapshot" {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Invalid Git snapshot cleanup token: {token}"
            )));
        }
        Self::validate_snapshot_cleanup_component(token, "shadow_key", parts[2])?;
        Self::validate_snapshot_cleanup_component(token, "snapshot_ref_id", parts[3])?;
        Self::validate_commit_hash(token, parts[4])?;
        Ok((parts[2], parts[3], parts[4]))
    }

    fn validate_snapshot_cleanup_component(token: &str, label: &str, value: &str) -> Result<()> {
        let is_safe = !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
        if is_safe {
            return Ok(());
        }

        Err(ah_fs_snapshots_traits::Error::provider(format!(
            "Invalid Git snapshot cleanup token: unsafe {label} component in {token}"
        )))
    }

    fn validate_commit_hash(token: &str, value: &str) -> Result<()> {
        if (40..=64).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Ok(());
        }

        Err(ah_fs_snapshots_traits::Error::provider(format!(
            "Invalid Git snapshot cleanup token: invalid commit hash in {token}"
        )))
    }

    fn exact_shadow_repo_from_key(&self, token: &str, shadow_key: &str) -> Result<PathBuf> {
        let root = self.shadow_repo_dir.canonicalize().map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Cannot resolve Git shadow root for cleanup token {token}: {error}"
            ))
        })?;
        let candidate = self.shadow_repo_dir.join(shadow_key);
        let resolved = candidate.canonicalize().map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Cannot resolve Git shadow repository for cleanup token {token}: {error}"
            ))
        })?;
        if resolved.parent() != Some(root.as_path()) {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Git snapshot cleanup token resolves outside the configured shadow root: {token}"
            )));
        }
        Ok(resolved)
    }

    fn snapshot_shadow_repo(&self, snap: &SnapshotRef) -> Result<Option<PathBuf>> {
        if snap.provider != SnapshotProviderKind::Git {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Git presence check received a {:?} snapshot",
                snap.provider
            )));
        }
        Self::validate_commit_hash("Git snapshot presence metadata", &snap.id)?;

        let shadow_repo = snap.meta.get("shadow_repo").ok_or_else(|| {
            ah_fs_snapshots_traits::Error::provider(
                "Git snapshot presence metadata is missing shadow_repo",
            )
        })?;
        if shadow_repo.trim() != shadow_repo || shadow_repo.is_empty() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "Git snapshot presence metadata has an invalid shadow_repo path",
            ));
        }
        let shadow_repo = PathBuf::from(shadow_repo);
        if !shadow_repo.is_absolute() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Git snapshot shadow repository '{}' is outside the configured shadow root '{}'",
                shadow_repo.display(),
                self.shadow_repo_dir.display()
            )));
        }
        let shadow_key =
            shadow_repo.file_name().and_then(|name| name.to_str()).ok_or_else(|| {
                ah_fs_snapshots_traits::Error::provider(
                    "Git snapshot shadow repository has no valid repository key",
                )
            })?;
        Self::validate_snapshot_cleanup_component(
            "Git snapshot presence metadata",
            "shadow_key",
            shadow_key,
        )?;

        let canonical_root = self.shadow_repo_dir.canonicalize().map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Cannot resolve configured Git shadow root '{}': {error}",
                self.shadow_repo_dir.display()
            ))
        })?;
        let shadow_parent = shadow_repo.parent().ok_or_else(|| {
            ah_fs_snapshots_traits::Error::provider(
                "Git snapshot shadow repository has no parent directory",
            )
        })?;
        let canonical_parent = shadow_parent.canonicalize().map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Cannot resolve Git shadow repository parent for '{}': {error}",
                shadow_repo.display()
            ))
        })?;
        if canonical_parent != canonical_root {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Git snapshot shadow repository '{}' is outside the configured shadow root '{}'",
                shadow_repo.display(),
                self.shadow_repo_dir.display()
            )));
        }

        let metadata = match std::fs::symlink_metadata(&shadow_repo) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(ah_fs_snapshots_traits::Error::provider(format!(
                    "Cannot inspect Git shadow repository '{}': {error}",
                    shadow_repo.display()
                )));
            }
        };
        if metadata.file_type().is_symlink() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Git snapshot shadow repository '{}' is a symlink",
                shadow_repo.display()
            )));
        }
        if !metadata.is_dir() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Git snapshot shadow repository '{}' is not a directory",
                shadow_repo.display()
            )));
        }

        let canonical_repo = shadow_repo.canonicalize().map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Cannot resolve Git shadow repository '{}': {error}",
                shadow_repo.display()
            ))
        })?;
        if canonical_repo.parent() != Some(canonical_root.as_path()) {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Git snapshot shadow repository '{}' does not resolve to its exact persisted path",
                shadow_repo.display()
            )));
        }

        let snapshot_ref = snap.meta.get("snapshot_ref");
        let cleanup_token = snap.meta.get(ah_fs_snapshots_traits::SNAPSHOT_CLEANUP_TOKEN_META_KEY);
        match (snapshot_ref, cleanup_token) {
            (Some(snapshot_ref), Some(cleanup_token)) => {
                let (token_shadow_key, snapshot_ref_id, token_commit) =
                    Self::parse_snapshot_cleanup_token(cleanup_token)?;
                let expected_ref = format!("refs/agent-harbor/snapshots/{snapshot_ref_id}");
                if token_shadow_key != shadow_key
                    || token_commit != snap.id
                    || snapshot_ref != &expected_ref
                {
                    return Err(ah_fs_snapshots_traits::Error::provider(
                        "Git snapshot ref, cleanup token, commit, and shadow repository do not identify the same snapshot",
                    ));
                }
            }
            (None, None) => {}
            _ => {
                return Err(ah_fs_snapshots_traits::Error::provider(
                    "Git retained snapshot metadata must contain both snapshot_ref and cleanup_token",
                ));
            }
        }

        Ok(Some(shadow_repo))
    }

    fn exact_revision_presence(
        &self,
        snap: &SnapshotRef,
        shadow_repo: &Path,
    ) -> Result<SnapshotPresence> {
        let revision = snap.meta.get("snapshot_ref").map_or_else(|| snap.id.clone(), Clone::clone);
        let commit_revision = format!("{revision}^{{commit}}");
        let output = Self::git_command()
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &commit_revision,
            ])
            .current_dir(shadow_repo)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .map_err(|error| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to inspect Git snapshot revision {revision}: {error}"
                ))
            })?;
        if !output.status.success() {
            if output.status.code() == Some(1) && output.stdout.is_empty() {
                return Ok(SnapshotPresence::Missing);
            }
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to inspect Git snapshot revision {revision}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }

        let actual_commit = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if actual_commit != snap.id {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Git snapshot revision {revision} resolves to {actual_commit}, expected {}",
                snap.id
            )));
        }
        Ok(SnapshotPresence::Present)
    }

    fn delete_snapshot_ref_exact(&self, token: &str) -> Result<()> {
        let (shadow_key, snapshot_ref_id, expected_commit) =
            Self::parse_snapshot_cleanup_token(token)?;
        let shadow_repo = self.exact_shadow_repo_from_key(token, shadow_key)?;
        let snapshot_ref = format!("refs/agent-harbor/snapshots/{snapshot_ref_id}");
        let lock = self.repo_lock(&shadow_repo);
        let _guard = lock.lock().map_err(|error| Self::lock_poisoned_error(&shadow_repo, error))?;

        let commit_ref = format!("{snapshot_ref}^{{commit}}");
        let lookup = Self::git_command()
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &commit_ref,
            ])
            .current_dir(&shadow_repo)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .map_err(|error| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to inspect Git snapshot ref {snapshot_ref}: {error}"
                ))
            })?;
        if !lookup.status.success() {
            if lookup.status.code() == Some(1) && lookup.stdout.is_empty() {
                return Ok(());
            }
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to inspect Git snapshot ref {snapshot_ref}: {}",
                String::from_utf8_lossy(&lookup.stderr).trim()
            )));
        }
        let actual_commit = String::from_utf8_lossy(&lookup.stdout).trim().to_string();
        if actual_commit != expected_commit {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Refusing to delete Git snapshot ref {snapshot_ref}: expected {expected_commit}, found {actual_commit}"
            )));
        }

        let deletion = Self::git_command()
            .args(["update-ref", "-d", &snapshot_ref, expected_commit])
            .current_dir(&shadow_repo)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .map_err(|error| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to delete Git snapshot ref {snapshot_ref}: {error}"
                ))
            })?;
        if !deletion.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to exact-delete Git snapshot ref {snapshot_ref}: {}",
                String::from_utf8_lossy(&deletion.stderr).trim()
            )));
        }
        Ok(())
    }

    fn parse_managed_worktree_token<'a>(
        token: &'a str,
        token_kind: &str,
    ) -> Result<(&'a str, &'a str)> {
        let parts: Vec<&str> = token.split(':').collect();
        if parts.len() != 4 || parts[0] != "git" || parts[1] != token_kind {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Invalid Git cleanup token: {}",
                token
            )));
        }

        let session_id = parts[2];
        let branch_name = parts[3];
        Self::validate_cleanup_token_component(token, "session_id", session_id)?;
        Self::validate_cleanup_token_component(token, "branch_name", branch_name)?;
        Ok((session_id, branch_name))
    }

    fn validate_cleanup_token_component(token: &str, label: &str, value: &str) -> Result<()> {
        let is_safe = !value.is_empty()
            && value != "."
            && value != ".."
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'));
        if is_safe {
            return Ok(());
        }

        Err(ah_fs_snapshots_traits::Error::provider(format!(
            "Invalid Git cleanup token: unsafe {label} component in {token}"
        )))
    }

    fn repo_lock(&self, repo: &Path) -> Arc<Mutex<()>> {
        let key = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
        let mut locks = self.repo_locks.lock().unwrap();
        Arc::clone(locks.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
    }

    fn lock_poisoned_error(
        repo: &Path,
        err: std::sync::PoisonError<std::sync::MutexGuard<'_, ()>>,
    ) -> ah_fs_snapshots_traits::Error {
        ah_fs_snapshots_traits::Error::provider(format!(
            "Git repository lock poisoned for {}: {}",
            repo.display(),
            err
        ))
    }

    fn parent_repo_from_worktree(worktree_path: &Path) -> Option<PathBuf> {
        let git_file = worktree_path.join(".git");
        let content = std::fs::read_to_string(git_file).ok()?;
        let gitdir = content.strip_prefix("gitdir: ")?.trim();
        let common_dir = Path::new(gitdir).parent()?.parent()?.to_path_buf();

        if common_dir.file_name().is_some_and(|name| name == ".git") {
            common_dir.parent().map(Path::to_path_buf)
        } else {
            Some(common_dir)
        }
    }

    /// Collect diagnostic metadata for health reporting.
    ///
    /// Gathers Git-specific diagnostic details that are surfaced in `ah health` output
    /// to help troubleshoot snapshot provider issues. All detection is lightweight
    /// (no heavy I/O or network operations).
    fn collect_diagnostic_metadata(&self, repo: &Path) -> HashMap<String, String> {
        let mut metadata = HashMap::new();

        // Git version (the actual version string, not just "available")
        if let Some(output) = Self::git_version_output() {
            if output.status.success() {
                let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
                metadata.insert("git_version".to_string(), version);
            }
        }

        // Repository root (resolved via git rev-parse --show-toplevel)
        if let Ok(output) = Self::git_command()
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(repo)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .reliable_output()
        {
            if output.status.success() {
                let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
                metadata.insert("repository_root".to_string(), root);
            }
        }

        // Shadow repo path and whether it exists
        let shadow_path = self.shadow_repo_path(repo);
        metadata.insert(
            "shadow_repo_path".to_string(),
            shadow_path.display().to_string(),
        );
        metadata.insert(
            "shadow_repo_exists".to_string(),
            shadow_path.exists().to_string(),
        );

        // Worktrees directory
        metadata.insert(
            "worktrees_directory".to_string(),
            self.worktree_dir.display().to_string(),
        );

        // Git worktree support (older Git < 2.5 does not have `git worktree`)
        let worktree_supported = Self::git_command()
            .args(["worktree", "list"])
            .current_dir(repo)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        metadata.insert(
            "worktree_support".to_string(),
            worktree_supported.to_string(),
        );

        // Repository state (in-progress merge/rebase/bisect/etc.)
        let repo_state = self.detect_repo_state(repo);
        metadata.insert("repository_state".to_string(), repo_state);

        metadata
    }

    /// Detect in-progress git operations that could interfere with snapshots.
    ///
    /// Checks for state indicator files in the `.git` directory as documented in:
    /// <https://git-scm.com/docs/git-status#_output>
    /// <https://github.com/git/git/blob/master/wt-status.c>
    fn detect_repo_state(&self, repo: &Path) -> String {
        // Use git rev-parse --git-dir to find the actual .git directory
        let git_dir = match Self::git_command()
            .args(["rev-parse", "--git-dir"])
            .current_dir(repo)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .reliable_output()
        {
            Ok(output) if output.status.success() => {
                let dir = String::from_utf8_lossy(&output.stdout).trim().to_string();
                let path = PathBuf::from(&dir);
                if path.is_absolute() {
                    path
                } else {
                    repo.join(path)
                }
            }
            _ => return "unknown".to_string(),
        };

        // Check for various in-progress operations by looking for state indicator files
        if git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists() {
            "rebase in progress".to_string()
        } else if git_dir.join("MERGE_HEAD").exists() {
            "merge in progress".to_string()
        } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
            "cherry-pick in progress".to_string()
        } else if git_dir.join("REVERT_HEAD").exists() {
            "revert in progress".to_string()
        } else if git_dir.join("BISECT_LOG").exists() {
            "bisect in progress".to_string()
        } else {
            "clean".to_string()
        }
    }

    /// Ensure the shadow repository exists and is properly configured.
    #[cfg(test)]
    fn ensure_shadow_repo(&self, repo_path: &Path) -> Result<PathBuf> {
        self.ensure_shadow_repo_with_hooks(repo_path, || {}, || {})
    }

    #[cfg(test)]
    fn ensure_shadow_repo_with_hooks<BeforePublish, OnContention>(
        &self,
        repo_path: &Path,
        before_publish: BeforePublish,
        on_contention: OnContention,
    ) -> Result<PathBuf>
    where
        BeforePublish: FnOnce(),
        OnContention: FnOnce(),
    {
        let shadow_path = self.shadow_repo_path(repo_path);
        let _lock = self.acquire_shadow_transaction_lock(&shadow_path, on_contention)?;
        self.ensure_shadow_repo_locked(repo_path, &shadow_path, before_publish)
    }

    fn acquire_shadow_transaction_lock<F>(
        &self,
        shadow_path: &Path,
        on_contention: F,
    ) -> Result<fslock::LockFile>
    where
        F: FnOnce(),
    {
        std::fs::create_dir_all(&self.shadow_repo_dir).map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to create Git shadow repository root '{}': {error}",
                self.shadow_repo_dir.display()
            ))
        })?;

        // The lock must be a sibling of the repository: placing it inside the
        // target would publish the target directory before initialization was
        // complete, which is the race this transaction prevents.
        let lock_path = shadow_path.with_extension("transaction.lock");
        let mut lock = fslock::LockFile::open(&lock_path).map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to open Git shadow transaction lock '{}': {error}",
                lock_path.display()
            ))
        })?;
        let acquired = lock.try_lock().map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to acquire Git shadow transaction lock '{}': {error}",
                lock_path.display()
            ))
        })?;
        if !acquired {
            on_contention();
            lock.lock().map_err(|error| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to acquire Git shadow transaction lock '{}': {error}",
                    lock_path.display()
                ))
            })?;
        }
        Ok(lock)
    }

    fn ensure_shadow_repo_locked<F>(
        &self,
        repo_path: &Path,
        shadow_path: &Path,
        before_publish: F,
    ) -> Result<PathBuf>
    where
        F: FnOnce(),
    {
        let main_git_objects = self.get_main_repo_objects_path(repo_path)?;
        let staging_root = shadow_path.with_extension("transaction");
        self.remove_shadow_staging_root(&staging_root)?;

        match std::fs::symlink_metadata(shadow_path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "Git shadow repository '{}' is not a real directory",
                        shadow_path.display()
                    )));
                }
                self.validate_shadow_repo(shadow_path, &main_git_objects)?;
                return Ok(shadow_path.to_path_buf());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to inspect Git shadow repository '{}': {error}",
                    shadow_path.display()
                )));
            }
        }

        // Build the complete bare repository under the same parent and expose
        // it with one rename. No caller can observe a bare repository whose
        // alternate object store has not been configured yet. A fixed,
        // per-shadow staging parent lets the next lock owner remove residue
        // left by a process crash without touching another shadow transaction.
        std::fs::create_dir(&staging_root).map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to create Git shadow transaction directory '{}': {error}",
                staging_root.display()
            ))
        })?;
        let publish_result = (|| {
            let staging = tempfile::Builder::new()
                .prefix("staging-")
                .tempdir_in(&staging_root)
                .map_err(|error| {
                    ah_fs_snapshots_traits::Error::provider(format!(
                        "Failed to create transactional Git shadow directory: {error}"
                    ))
                })?;
            self.initialize_shadow_repo(staging.path(), &main_git_objects)?;
            before_publish();
            std::fs::rename(staging.path(), shadow_path).map_err(|error| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to publish Git shadow repository '{}': {error}",
                    shadow_path.display()
                ))
            })?;
            let _published_path = staging.keep();

            self.validate_shadow_repo(shadow_path, &main_git_objects)?;
            Ok(shadow_path.to_path_buf())
        })();
        let cleanup_result = self.remove_shadow_staging_root(&staging_root);
        match (publish_result, cleanup_result) {
            (Ok(shadow), Ok(())) => Ok(shadow),
            (Ok(_), Err(cleanup_error)) => Err(cleanup_error),
            (Err(publish_error), Ok(())) => Err(publish_error),
            (Err(publish_error), Err(cleanup_error)) => {
                Err(ah_fs_snapshots_traits::Error::provider(format!(
                    "{publish_error}; additionally failed to clean the shadow transaction: {cleanup_error}"
                )))
            }
        }
    }

    fn remove_shadow_staging_root(&self, staging_root: &Path) -> Result<()> {
        match std::fs::symlink_metadata(staging_root) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                Err(ah_fs_snapshots_traits::Error::provider(format!(
                    "Git shadow transaction path '{}' is not a real directory",
                    staging_root.display()
                )))
            }
            Ok(_) => std::fs::remove_dir_all(staging_root).map_err(|error| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to clean Git shadow transaction directory '{}': {error}",
                    staging_root.display()
                ))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to inspect Git shadow transaction directory '{}': {error}",
                staging_root.display()
            ))),
        }
    }

    fn initialize_shadow_repo(&self, shadow_path: &Path, main_git_objects: &Path) -> Result<()> {
        let init = Self::git_command()
            .args(["init", "--bare", "--quiet"])
            .arg(shadow_path)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .reliable_output()
            .map_err(|error| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to initialize Git shadow repository: {error}"
                ))
            })?;
        if !init.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to initialize Git shadow repository: {}",
                String::from_utf8_lossy(&init.stderr).trim()
            )));
        }

        for args in [
            ["config", "gc.auto", "0"],
            ["config", "receive.denyCurrentBranch", "ignore"],
        ] {
            let output = Self::git_command()
                .args(args)
                .current_dir(shadow_path)
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .reliable_output()
                .map_err(|error| {
                    ah_fs_snapshots_traits::Error::provider(format!(
                        "Failed to configure Git shadow repository: {error}"
                    ))
                })?;
            if !output.status.success() {
                return Err(ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to configure Git shadow repository: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )));
            }
        }

        let alternates_file = shadow_path.join("objects/info/alternates");
        std::fs::write(
            &alternates_file,
            format!("{}\n", main_git_objects.display()),
        )
        .map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to configure Git shadow alternates '{}': {error}",
                alternates_file.display()
            ))
        })?;
        Ok(())
    }

    fn validate_shadow_repo(&self, shadow_path: &Path, main_git_objects: &Path) -> Result<()> {
        let metadata = std::fs::symlink_metadata(shadow_path).map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to inspect Git shadow repository '{}': {error}",
                shadow_path.display()
            ))
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Git shadow repository '{}' is not a real directory",
                shadow_path.display()
            )));
        }

        let bare = Self::git_command()
            .args(["rev-parse", "--is-bare-repository"])
            .current_dir(shadow_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .map_err(|error| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to validate Git shadow repository '{}': {error}",
                    shadow_path.display()
                ))
            })?;
        if !bare.status.success() || String::from_utf8_lossy(&bare.stdout).trim() != "true" {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Git shadow repository '{}' is incomplete or malformed: {}",
                shadow_path.display(),
                String::from_utf8_lossy(&bare.stderr).trim()
            )));
        }

        let alternates_file = shadow_path.join("objects/info/alternates");
        let alternates = std::fs::read_to_string(&alternates_file).map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Git shadow repository '{}' has no readable alternates file: {error}",
                shadow_path.display()
            ))
        })?;
        let entries: Vec<&str> = alternates.lines().filter(|entry| !entry.is_empty()).collect();
        if entries.len() != 1 {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Git shadow repository '{}' has malformed alternate topology",
                shadow_path.display()
            )));
        }
        let configured_objects = canonicalize_for_git(entries[0]).map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Git shadow repository '{}' references an inaccessible alternate '{}': {error}",
                shadow_path.display(),
                entries[0]
            ))
        })?;
        if configured_objects != main_git_objects {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Git shadow repository '{}' references alternate '{}', expected '{}'",
                shadow_path.display(),
                configured_objects.display(),
                main_git_objects.display()
            )));
        }
        Ok(())
    }

    /// Get the path to the main repository's .git/objects directory
    fn get_main_repo_objects_path(&self, repo_path: &Path) -> Result<PathBuf> {
        // Use git rev-parse --git-common-dir to get the main repo path
        let output = Self::git_command()
            .args(["rev-parse", "--git-common-dir"])
            .current_dir(repo_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .reliable_output()
            .map_err(|e| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to get git common dir: {}",
                    e
                ))
            })?;

        if !output.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "Failed to get git common directory",
            ));
        }

        let common_dir = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        let main_git_dir = if common_dir.is_absolute() {
            common_dir
        } else {
            repo_path.join(common_dir)
        };

        // This value is written straight into the shadow repository's
        // `objects/info/alternates`, which Git parses, so it must be
        // canonicalized into a Git-readable spelling.
        canonicalize_for_git(main_git_dir.join("objects")).map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to resolve git common object directory: {error}"
            ))
        })
    }

    /// Create a snapshot commit in the shadow repository.
    fn create_snapshot_commit(
        &self,
        worktree_repo: &Path,
        shadow_repo: &Path,
        label: Option<&str>,
        options: SnapshotOptions,
    ) -> Result<String> {
        // Get the current HEAD commit from worktree repo
        let head_commit = Self::git_command()
            .args(["rev-parse", "HEAD"])
            .current_dir(worktree_repo)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .reliable_output()
            .map_err(|e| {
                ah_fs_snapshots_traits::Error::provider(format!("Failed to get HEAD commit: {}", e))
            })?;

        if !head_commit.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "Failed to get HEAD commit from worktree repository",
            ));
        }

        let head_commit = String::from_utf8_lossy(&head_commit.stdout).trim().to_string();

        // A concurrently rewritten worktree can make Git's file reads fail or,
        // on mmap-based reads, terminate with SIGBUS. Each retry starts from a
        // separate index; if the worktree remains unstable, the final failure
        // is returned to the caller.
        let tree_hash = retry_snapshot_staging(|| {
            self.stage_snapshot_tree_once(worktree_repo, shadow_repo, &head_commit, options)
        })
        .map_err(GitStagingFailure::into_provider_error)?;

        // Create commit message
        let commit_message = match label {
            Some(label) => format!("AH Snapshot: {}", label),
            None => "AH Snapshot".to_string(),
        };

        // Create commit using git commit-tree
        let mut commit_tree_args = vec!["commit-tree", "-m", &commit_message, "-p", &head_commit];
        commit_tree_args.push(&tree_hash);

        // `git commit-tree` requires author/committer identity even though these commits are
        // internal implementation details (not user-authored). Provide a stable identity so
        // snapshot creation doesn't depend on global git config in developer/CI environments.
        const SNAPSHOT_IDENTITY_NAME: &str = "Agent Harbor";
        const SNAPSHOT_IDENTITY_EMAIL: &str = "agent-harbor@localhost";

        let commit_output = Self::git_command()
            .args(&commit_tree_args)
            .current_dir(shadow_repo)
            .env("GIT_AUTHOR_NAME", SNAPSHOT_IDENTITY_NAME)
            .env("GIT_AUTHOR_EMAIL", SNAPSHOT_IDENTITY_EMAIL)
            .env("GIT_COMMITTER_NAME", SNAPSHOT_IDENTITY_NAME)
            .env("GIT_COMMITTER_EMAIL", SNAPSHOT_IDENTITY_EMAIL)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .map_err(|e| {
                ah_fs_snapshots_traits::Error::provider(format!("Failed to create commit: {}", e))
            })?;

        if !commit_output.status.success() {
            let stderr = String::from_utf8_lossy(&commit_output.stderr);
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to create snapshot commit: {}",
                stderr
            )));
        }

        let commit_hash = String::from_utf8_lossy(&commit_output.stdout).trim().to_string();
        // The alternate intentionally supplies base history, but every object
        // introduced by this snapshot, including the commit itself, must be
        // owned by the shadow before a retained ref can make it durable.
        Self::localize_snapshot_objects(shadow_repo, &commit_hash, &head_commit)?;

        // Check the returned snapshot graph. Reflogs are unrelated to this
        // transaction and can grow independently of the snapshot being
        // published.
        let integrity = Self::git_command()
            .args([
                "fsck",
                "--connectivity-only",
                "--strict",
                "--no-dangling",
                "--no-reflogs",
                "--no-progress",
                &commit_hash,
            ])
            .current_dir(shadow_repo)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .reliable_output()
            .map_err(|error| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to validate snapshot commit connectivity: {error}"
                ))
            })?;
        if !integrity.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Snapshot commit failed connectivity validation: {}",
                String::from_utf8_lossy(&integrity.stderr).trim()
            )));
        }

        Ok(commit_hash)
    }

    fn stage_snapshot_tree_once(
        &self,
        worktree_repo: &Path,
        shadow_repo: &Path,
        head_commit: &str,
        options: SnapshotOptions,
    ) -> std::result::Result<String, GitStagingFailure> {
        // Git updates an index by renaming `<index>.lock` over the index path.
        // Use a non-existent path instead of an open NamedTempFile so Windows
        // permits Git to replace the destination.
        let temp_index_dir = tempfile::tempdir()
            .map_err(|error| GitStagingFailure::io(GitStagingStep::CreateIndex, error))?;
        let temp_index_path = temp_index_dir.path().join("index");
        // `GIT_OBJECT_DIRECTORY` is consumed by Git itself, so it must be
        // canonicalized into a Git-readable spelling (no Windows `\\?\`).
        let shadow_objects = canonicalize_for_git(shadow_repo.join("objects"))
            .map_err(|error| GitStagingFailure::io(GitStagingStep::CreateIndex, error))?;

        let mut read_tree = Self::git_command();
        read_tree
            .args(["read-tree", head_commit])
            .current_dir(worktree_repo)
            .env("GIT_INDEX_FILE", &temp_index_path)
            .env("GIT_OBJECT_DIRECTORY", &shadow_objects)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        Self::run_snapshot_staging_command(GitStagingStep::ReadTree, &mut read_tree)?;

        let add_args: &[&str] = match options.file_scope {
            SnapshotFileScope::All => &["add", "--all", "--force"],
            SnapshotFileScope::ProviderDefault if self.include_untracked => &["add", "--all"],
            SnapshotFileScope::ProviderDefault => &["add", "--update"],
        };
        let mut add = Self::git_command();
        add.args(add_args)
            .current_dir(worktree_repo)
            .env("GIT_INDEX_FILE", &temp_index_path)
            .env("GIT_OBJECT_DIRECTORY", &shadow_objects)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        Self::run_snapshot_staging_command(GitStagingStep::Add, &mut add)?;

        // Running from the bare shadow repository gives write-tree only the
        // staged index and object database. In particular, it has no live
        // worktree in which to revalidate racily clean entries.
        let mut write_tree = Self::git_command();
        write_tree
            .arg("write-tree")
            .current_dir(shadow_repo)
            .env("GIT_INDEX_FILE", &temp_index_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output =
            Self::run_snapshot_staging_command(GitStagingStep::WriteTree, &mut write_tree)?;
        let tree_hash = String::from_utf8_lossy(&output.stdout).trim().to_string();

        Ok(tree_hash)
    }

    fn localize_snapshot_objects(
        shadow_repo: &Path,
        commit_hash: &str,
        head_commit: &str,
    ) -> Result<()> {
        let pack_prefix = shadow_repo.join("objects/pack/ah-snapshot");
        let mut command = Self::git_command();
        command
            .arg("pack-objects")
            .arg("--revs")
            .arg(&pack_prefix)
            .current_dir(shadow_repo)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("LC_ALL", "C");
        let mut child = command.spawn().map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to start Git snapshot object localization: {error}"
            ))
        })?;
        let write_result = match child.stdin.as_mut() {
            Some(stdin) => {
                writeln!(stdin, "{commit_hash}").and_then(|()| writeln!(stdin, "^{head_commit}"))
            }
            None => Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "git pack-objects stdin was unavailable",
            )),
        };
        drop(child.stdin.take());
        let output = child.reliable_wait_with_output().map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to wait for Git snapshot object localization: {error}"
            ))
        })?;
        if !output.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to localize Git snapshot objects: {} (git exited with {})",
                String::from_utf8_lossy(&output.stderr).trim(),
                output.status
            )));
        }
        write_result.map_err(|error| {
            ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to provide Git snapshot object revisions: {error}"
            ))
        })?;
        Ok(())
    }

    fn run_snapshot_staging_command(
        step: GitStagingStep,
        command: &mut Command,
    ) -> std::result::Result<Output, GitStagingFailure> {
        // Retry classification below matches Git's stable C-locale diagnostics.
        command.env("LC_ALL", "C");
        let output =
            command.reliable_output().map_err(|error| GitStagingFailure::io(step, error))?;
        if output.status.success() {
            Ok(output)
        } else {
            Err(GitStagingFailure::command(step, output))
        }
    }

    fn reset_snapshot_worktree_to_parent(
        &self,
        worktree_path: &Path,
        shadow_repo: &Path,
        snapshot_id: &str,
    ) -> Result<()> {
        let parents_output = Self::git_command()
            .args(["rev-list", "--parents", "-n", "1", snapshot_id])
            .current_dir(shadow_repo)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .map_err(|e| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to inspect snapshot commit parents: {e}"
                ))
            })?;

        if !parents_output.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to inspect snapshot commit parents: {}",
                String::from_utf8_lossy(&parents_output.stderr).trim()
            )));
        }

        let stdout = String::from_utf8_lossy(&parents_output.stdout);
        let mut commits = stdout.split_whitespace();
        let _snapshot = commits.next();
        let Some(parent) = commits.next() else {
            return Ok(());
        };

        let reset_output = Self::git_command()
            .args(["reset", "--mixed", parent])
            .current_dir(worktree_path)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .reliable_output()
            .map_err(|e| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to reset snapshot worktree to parent commit: {e}"
                ))
            })?;

        if !reset_output.status.success() {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to reset snapshot worktree to parent commit: {}",
                String::from_utf8_lossy(&reset_output.stderr).trim()
            )));
        }

        Ok(())
    }

    fn release_readonly_mount_path(&self, mount_path: &Path) -> Result<()> {
        let mount = {
            let mut mounts = self.readonly_mounts.lock().unwrap();
            let Some(index) = mounts.iter().position(|mount| mount.path == mount_path) else {
                return Ok(());
            };
            mounts.remove(index)
        };

        let mut failures = Vec::new();
        let debug_enabled = std::env::var("FS_SNAPSHOTS_HARNESS_DEBUG").is_ok();
        if debug_enabled {
            debug!(
                "GitProvider: cleaning readonly worktree {} (shadow repo {})",
                mount.path.display(),
                mount.shadow_repo.display()
            );
        }

        let removal_status = Self::git_command()
            .args(["worktree", "remove", "--force"])
            .arg(&mount.path)
            .current_dir(&mount.shadow_repo)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        if debug_enabled {
            match &removal_status {
                Ok(status) => debug!(
                    "GitProvider: git worktree remove status for {}: {}",
                    mount.path.display(),
                    status
                ),
                Err(err) => debug!(
                    "GitProvider: git worktree remove spawn failed for {}: {}",
                    mount.path.display(),
                    err
                ),
            }
        }

        if mount.path.exists() {
            if debug_enabled {
                debug!(
                    "GitProvider: readonly worktree still exists after git remove: {}",
                    mount.path.display()
                );
            }
            if let Err(err) = std::fs::remove_dir_all(&mount.path) {
                failures.push(format!(
                    "{} (fs remove failed: {})",
                    mount.path.display(),
                    err
                ));
            } else if debug_enabled {
                debug!(
                    "GitProvider: fs::remove_dir_all succeeded for {}",
                    mount.path.display()
                );
            }
        }

        if mount.path.exists() {
            let detail = match removal_status {
                Ok(status) => format!("git worktree remove exit status {}", status),
                Err(err) => format!("git worktree remove failed to start: {}", err),
            };
            failures.push(format!(
                "{} (still exists after cleanup; {})",
                mount.path.display(),
                detail
            ));
        } else if debug_enabled {
            debug!(
                "GitProvider: readonly worktree removed successfully: {}",
                mount.path.display()
            );
        }

        if failures.is_empty() {
            Ok(())
        } else {
            if mount.path.exists() {
                self.readonly_mounts.lock().unwrap().push(mount);
            }
            Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to cleanup readonly worktree: {}",
                failures.join("; ")
            )))
        }
    }

    fn cleanup_readonly_mounts(&self) -> Result<()> {
        let mount_paths = self
            .readonly_mounts
            .lock()
            .unwrap()
            .iter()
            .map(|mount| mount.path.clone())
            .collect::<Vec<_>>();
        let mut failures = Vec::new();

        for mount_path in mount_paths {
            if let Err(err) = self.release_readonly_mount_path(&mount_path) {
                failures.push(err.to_string());
            }
        }

        if failures.is_empty() {
            Ok(())
        } else {
            Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to cleanup readonly worktrees: {}",
                failures.join("; ")
            )))
        }
    }
}

impl Default for GitProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FsSnapshotProvider for GitProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::Git
    }

    fn prepare_writable_workspace_with_branch(
        &self,
        _repo: &Path,
        mode: WorkingCopyMode,
        branch_id: &str,
    ) -> Result<PreparedWorkspace> {
        match mode {
            WorkingCopyMode::Worktree | WorkingCopyMode::CowOverlay | WorkingCopyMode::Isolated => {
                // For Git, the branch_id is the path to an existing worktree
                let path = PathBuf::from(branch_id);

                if !path.exists() {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "Git worktree path '{}' does not exist",
                        branch_id
                    )));
                }

                if !path.is_dir() {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "Git worktree path '{}' is not a directory",
                        branch_id
                    )));
                }

                // Verify it's actually a git worktree or repository
                let is_git = Self::git_command()
                    .args(["-C", &path.to_string_lossy(), "rev-parse", "--git-dir"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);

                if !is_git {
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "Path '{}' is not a Git repository or worktree",
                        branch_id
                    )));
                }

                tracing::info!(
                    branch_id = %branch_id,
                    "Reusing existing Git worktree"
                );

                Ok(PreparedWorkspace {
                    exec_path: path,
                    working_copy: WorkingCopyMode::Worktree,
                    provider: self.kind(),
                    cleanup_token: format!("git:reuse:{}", branch_id),
                })
            }
            WorkingCopyMode::InPlace => Err(ah_fs_snapshots_traits::Error::provider(
                "Git branch reuse does not support InPlace mode",
            )),
        }
    }

    fn detect_capabilities(&self, repo: &Path) -> ProviderCapabilities {
        if !Self::git_available() {
            return ProviderCapabilities {
                kind: self.kind(),
                score: 0,
                supports_cow_overlay: false,
                notes: vec!["Git command not available".to_string()],
                metadata: HashMap::new(),
            };
        }

        if !Self::is_git_repo(repo) {
            return ProviderCapabilities {
                kind: self.kind(),
                score: 0,
                supports_cow_overlay: false,
                notes: vec!["Path is not a Git repository".to_string()],
                metadata: HashMap::new(),
            };
        }

        // Collect Git-specific diagnostic metadata for health reporting
        let metadata = self.collect_diagnostic_metadata(repo);

        // Git provider has a moderate score as a fallback
        ProviderCapabilities {
            kind: self.kind(),
            score: 10,
            supports_cow_overlay: false, // Git doesn't support true CoW
            notes: vec![
                "Git-based snapshots available".to_string(),
                format!("Shadow repo: {}", self.shadow_repo_path(repo).display()),
            ],
            metadata,
        }
    }

    fn prepare_writable_workspace(
        &self,
        repo: &Path,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        match mode {
            WorkingCopyMode::InPlace => {
                // For in-place mode, just return the repo path directly
                Ok(PreparedWorkspace {
                    exec_path: repo.to_path_buf(),
                    working_copy: mode,
                    provider: self.kind(),
                    cleanup_token: format!("git:inplace:{}", repo.display()),
                })
            }
            WorkingCopyMode::Worktree => {
                // Create a git worktree for isolated workspace
                let session_id = ah_fs_snapshots_traits::generate_unique_id();
                let worktree_path = self.worktree_path(&session_id, "main");

                // Ensure parent directory exists
                if let Some(parent) = worktree_path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        ah_fs_snapshots_traits::Error::provider(format!(
                            "Failed to create worktree parent directory {}: {}",
                            parent.display(),
                            e
                        ))
                    })?;
                }

                let repo_lock = self.repo_lock(repo);
                let _guard =
                    repo_lock.lock().map_err(|err| Self::lock_poisoned_error(repo, err))?;

                // Create worktree - capture stderr for debugging
                let output = Self::git_command()
                    .args([
                        "worktree",
                        "add",
                        "--detach",
                        &worktree_path.to_string_lossy(),
                        "HEAD",
                    ])
                    .current_dir(repo)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .reliable_output()
                    .map_err(|e| {
                        ah_fs_snapshots_traits::Error::provider(format!(
                            "Failed to execute git worktree command: {}",
                            e
                        ))
                    })?;

                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    tracing::error!(
                        stderr = %stderr,
                        stdout = %stdout,
                        worktree_path = %worktree_path.display(),
                        repo = %repo.display(),
                        "Git worktree creation failed"
                    );
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "Failed to create git worktree at {}: {}",
                        worktree_path.display(),
                        stderr.trim()
                    )));
                }

                // The cleanup token must match the directory naming scheme.
                // We create the worktree with "main" suffix, so cleanup must use "main" too.
                Ok(PreparedWorkspace {
                    exec_path: worktree_path,
                    working_copy: mode,
                    provider: self.kind(),
                    cleanup_token: format!("git:worktree:{}:main", session_id),
                })
            }
            WorkingCopyMode::CowOverlay | WorkingCopyMode::Isolated => {
                // Fall back to worktree mode for Git
                self.prepare_writable_workspace(repo, WorkingCopyMode::Worktree)
            }
        }
    }

    fn snapshot_now(&self, ws: &PreparedWorkspace, label: Option<&str>) -> Result<SnapshotRef> {
        self.snapshot_now_with_options(ws, label, SnapshotOptions::default())
    }

    fn snapshot_now_with_options(
        &self,
        ws: &PreparedWorkspace,
        label: Option<&str>,
        options: SnapshotOptions,
    ) -> Result<SnapshotRef> {
        let shadow_path = self.shadow_repo_path(&ws.exec_path);
        let _transaction_lock = self.acquire_shadow_transaction_lock(&shadow_path, || {})?;
        let shadow_repo = self.ensure_shadow_repo_locked(&ws.exec_path, &shadow_path, || {})?;
        let commit_hash =
            self.create_snapshot_commit(&ws.exec_path, &shadow_repo, label, options)?;

        let mut meta = HashMap::new();
        meta.insert(
            "shadow_repo".to_string(),
            shadow_repo.to_string_lossy().to_string(),
        );
        meta.insert("timestamp".to_string(), chrono::Utc::now().to_rfc3339());
        if options.retain_for_explicit_cleanup {
            let snapshot_ref_id = ah_fs_snapshots_traits::generate_unique_id();
            let snapshot_ref = format!("refs/agent-harbor/snapshots/{snapshot_ref_id}");
            let cleanup_token =
                Self::snapshot_cleanup_token(&shadow_repo, &snapshot_ref_id, &commit_hash)?;
            let ref_result = Self::git_command()
                .args(["update-ref", &snapshot_ref, &commit_hash, ""])
                .current_dir(&shadow_repo)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .reliable_output()
                .map_err(|error| {
                    ah_fs_snapshots_traits::Error::provider(format!(
                        "Failed to publish retained Git snapshot ref {snapshot_ref}: {error}"
                    ))
                })?;
            if !ref_result.status.success() {
                return Err(ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to publish retained Git snapshot ref {snapshot_ref}: {}",
                    String::from_utf8_lossy(&ref_result.stderr).trim()
                )));
            }
            meta.insert("snapshot_ref".to_string(), snapshot_ref);
            meta.insert("cleanup_token".to_string(), cleanup_token);
        }

        Ok(SnapshotRef {
            id: commit_hash,
            label: label.map(str::to_string),
            provider: self.kind(),
            meta,
        })
    }

    fn snapshot_presence(&self, snap: &SnapshotRef) -> Result<SnapshotPresence> {
        let Some(shadow_repo) = self.snapshot_shadow_repo(snap)? else {
            return Ok(SnapshotPresence::Missing);
        };

        let bare = Self::git_command()
            .args(["rev-parse", "--is-bare-repository"])
            .current_dir(&shadow_repo)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .map_err(|error| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to validate Git shadow repository '{}': {error}",
                    shadow_repo.display()
                ))
            })?;
        if !bare.status.success() || String::from_utf8_lossy(&bare.stdout).trim() != "true" {
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Git shadow repository '{}' is inaccessible or malformed: {}",
                shadow_repo.display(),
                String::from_utf8_lossy(&bare.stderr).trim()
            )));
        }

        self.exact_revision_presence(snap, &shadow_repo)
    }

    fn mount_readonly(&self, snap: &SnapshotRef) -> Result<PathBuf> {
        // For Git, create a temporary worktree at the snapshot commit
        let shadow_repo =
            PathBuf::from(snap.meta.get("shadow_repo").as_ref().ok_or_else(|| {
                ah_fs_snapshots_traits::Error::provider("Missing shadow_repo in snapshot metadata")
            })?);

        let session_id = ah_fs_snapshots_traits::generate_unique_id();
        let worktree_path = self.worktree_path(&session_id, "readonly");

        // Ensure parent directory exists
        if let Some(parent) = worktree_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to create worktree parent directory {}: {}",
                    parent.display(),
                    e
                ))
            })?;
        }

        let repo_lock = self.repo_lock(&shadow_repo);
        let _guard =
            repo_lock.lock().map_err(|err| Self::lock_poisoned_error(&shadow_repo, err))?;

        let output = Self::git_command()
            .args([
                "worktree",
                "add",
                "--detach",
                &worktree_path.to_string_lossy(),
                &snap.id,
            ])
            .current_dir(&shadow_repo)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .map_err(|e| {
                ah_fs_snapshots_traits::Error::provider(format!(
                    "Failed to execute git worktree command: {}",
                    e
                ))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            tracing::error!(
                stderr = %stderr,
                worktree_path = %worktree_path.display(),
                shadow_repo = %shadow_repo.display(),
                "Git readonly worktree creation failed"
            );
            return Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Failed to create readonly worktree for snapshot at {}: {}",
                worktree_path.display(),
                stderr.trim()
            )));
        }

        self.readonly_mounts.lock().unwrap().push(ReadonlyMount {
            path: worktree_path.clone(),
            shadow_repo,
        });

        Ok(worktree_path)
    }

    fn release_readonly_mount(&self, _snap: &SnapshotRef, mount_path: &Path) -> Result<()> {
        self.release_readonly_mount_path(mount_path)
    }

    fn branch_from_snapshot(
        &self,
        snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> Result<PreparedWorkspace> {
        match mode {
            WorkingCopyMode::Worktree => {
                let shadow_repo =
                    PathBuf::from(snap.meta.get("shadow_repo").as_ref().ok_or_else(|| {
                        ah_fs_snapshots_traits::Error::provider(
                            "Missing shadow_repo in snapshot metadata",
                        )
                    })?);

                let session_id = ah_fs_snapshots_traits::generate_unique_id();
                let branch_name = format!("ah-branch-{}", session_id);
                let worktree_path = self.worktree_path(&session_id, &branch_name);

                // Ensure parent directory exists
                if let Some(parent) = worktree_path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        ah_fs_snapshots_traits::Error::provider(format!(
                            "Failed to create worktree parent directory {}: {}",
                            parent.display(),
                            e
                        ))
                    })?;
                }

                let repo_lock = self.repo_lock(&shadow_repo);
                let _guard =
                    repo_lock.lock().map_err(|err| Self::lock_poisoned_error(&shadow_repo, err))?;

                // Create worktree from snapshot commit
                let output = Self::git_command()
                    .args([
                        "worktree",
                        "add",
                        "--detach",
                        &worktree_path.to_string_lossy(),
                        &snap.id,
                    ])
                    .current_dir(&shadow_repo)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .reliable_output()
                    .map_err(|e| {
                        ah_fs_snapshots_traits::Error::provider(format!(
                            "Failed to execute git worktree command: {}",
                            e
                        ))
                    })?;

                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    tracing::error!(
                        stderr = %stderr,
                        worktree_path = %worktree_path.display(),
                        shadow_repo = %shadow_repo.display(),
                        "Git branch worktree creation failed"
                    );
                    return Err(ah_fs_snapshots_traits::Error::provider(format!(
                        "Failed to create worktree for branch at {}: {}",
                        worktree_path.display(),
                        stderr.trim()
                    )));
                }

                self.reset_snapshot_worktree_to_parent(&worktree_path, &shadow_repo, &snap.id)?;

                Ok(PreparedWorkspace {
                    exec_path: worktree_path,
                    working_copy: mode,
                    provider: self.kind(),
                    cleanup_token: format!("git:branch:{}:{}", session_id, branch_name),
                })
            }
            _ => Err(ah_fs_snapshots_traits::Error::provider(
                "Git branching only supports Worktree mode",
            )),
        }
    }

    fn list_snapshots(
        &self,
        _directory: &Path,
    ) -> Result<Vec<ah_fs_snapshots_traits::SnapshotInfo>> {
        // Git provider doesn't store snapshots in a listable format like ZFS
        // Return empty list for now - Git snapshots are managed through git refs
        Ok(Vec::new())
    }

    fn cleanup(&self, token: &str) -> Result<()> {
        if token == "git:snapshot" || token.starts_with("git:snapshot:") {
            self.delete_snapshot_ref_exact(token)?;
            self.cleanup_readonly_mounts()
        } else if token.starts_with("git:inplace:") {
            // Nothing to cleanup for in-place mode
            self.cleanup_readonly_mounts()
        } else if token.starts_with("git:worktree:") {
            // Format: git:worktree:session_id:branch_name
            let worktree_path = self.managed_worktree_path_from_token(token, "worktree")?;

            // Read the .git file to find the parent repo for pruning later
            let parent_repo = Self::parent_repo_from_worktree(&worktree_path);
            let repo_lock = parent_repo.as_ref().map(|repo| self.repo_lock(repo));
            let _guard = match (&repo_lock, &parent_repo) {
                (Some(lock), Some(repo)) => {
                    Some(lock.lock().map_err(|err| Self::lock_poisoned_error(repo, err))?)
                }
                _ => None,
            };

            // Try to remove worktree using git command (this also cleans up the entry)
            let mut remove_cmd = Self::git_command();
            remove_cmd
                .args(["worktree", "remove", "--force"])
                .arg(&worktree_path)
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if let Some(parent) = &parent_repo {
                remove_cmd.current_dir(parent);
            }
            let _ = remove_cmd.status();

            // Remove worktree directory if it still exists
            let _ = std::fs::remove_dir_all(&worktree_path);

            // Prune the parent repo to remove any stale worktree entries
            if let Some(parent) = parent_repo {
                let _ = Self::git_command()
                    .args(["-C"])
                    .arg(&parent)
                    .args(["worktree", "prune"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            self.cleanup_readonly_mounts()
        } else if token.starts_with("git:branch:") {
            // Format: git:branch:session_id:branch_name
            let worktree_path = self.managed_worktree_path_from_token(token, "branch")?;

            // Read the .git file to find the parent repo for pruning later
            let parent_repo = Self::parent_repo_from_worktree(&worktree_path);
            let repo_lock = parent_repo.as_ref().map(|repo| self.repo_lock(repo));
            let _guard = match (&repo_lock, &parent_repo) {
                (Some(lock), Some(repo)) => {
                    Some(lock.lock().map_err(|err| Self::lock_poisoned_error(repo, err))?)
                }
                _ => None,
            };

            // Remove worktree
            let mut remove_cmd = Self::git_command();
            remove_cmd
                .args(["worktree", "remove", "--force"])
                .arg(&worktree_path)
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if let Some(parent) = &parent_repo {
                remove_cmd.current_dir(parent);
            }
            let _ = remove_cmd.status();

            // Remove worktree directory if it still exists
            let _ = std::fs::remove_dir_all(&worktree_path);

            // Prune the parent repo to remove any stale worktree entries
            if let Some(parent) = parent_repo {
                let _ = Self::git_command()
                    .args(["-C"])
                    .arg(&parent)
                    .args(["worktree", "prune"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            self.cleanup_readonly_mounts()
        } else if token.starts_with("git:reuse:") {
            // Format: git:reuse:worktree_path
            // For reused worktrees, we don't destroy them - they are meant to persist
            tracing::debug!(
                token = %token,
                "Skipping cleanup for reused Git worktree (persistence intended)"
            );
            self.cleanup_readonly_mounts()
        } else {
            Err(ah_fs_snapshots_traits::Error::provider(format!(
                "Invalid Git cleanup token: {}",
                token
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[serial_test::parallel(env)]
    fn the_snapshot_git_inherits_no_server_secret() {
        let command = super::GitProvider::git_command();
        assert!(ah_proc_contain::server_secrets::command_is_scrubbed(
            &command
        ));
    }

    use super::*;
    use std::ffi::{OsStr, OsString};
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    static GIT_TEST_LOG_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct GitTestLog {
        path: PathBuf,
        file: File,
    }

    impl GitTestLog {
        fn new(test_name: &str) -> Self {
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock before UNIX_EPOCH")
                .as_nanos();
            let sequence = GIT_TEST_LOG_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-fs-snapshots");
            std::fs::create_dir_all(&log_dir).expect("create Git snapshot test log directory");
            let path = log_dir.join(format!(
                "{test_name}-{}-{timestamp}-{sequence}.log",
                std::process::id()
            ));
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .expect("create unique Git snapshot test log");
            writeln!(file, "test={test_name}").expect("initialize Git snapshot test log");

            Self { path, file }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn record(&mut self, details: impl AsRef<str>) {
            writeln!(self.file, "{}", details.as_ref()).expect("append Git snapshot test log");
            self.file.flush().expect("flush Git snapshot test log");
        }

        fn run_git<I, S>(&mut self, cwd: &Path, args: I) -> Output
        where
            I: IntoIterator<Item = S>,
            S: AsRef<OsStr>,
        {
            let args: Vec<OsString> =
                args.into_iter().map(|arg| arg.as_ref().to_os_string()).collect();
            let output = GitProvider::git_command()
                .args(&args)
                .current_dir(cwd)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .reliable_output()
                .unwrap_or_else(|error| {
                    panic!(
                        "failed to run git command in {}: {error}; full log: {}",
                        cwd.display(),
                        self.path.display()
                    )
                });
            self.record(format!(
                "cwd={}\nargs={args:?}\nstatus={}\nstdout:\n{}\nstderr:\n{}",
                cwd.display(),
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
            output
        }

        fn git_success<I, S>(&mut self, cwd: &Path, args: I) -> Output
        where
            I: IntoIterator<Item = S>,
            S: AsRef<OsStr>,
        {
            let output = self.run_git(cwd, args);
            assert!(
                output.status.success(),
                "git command failed; full log: {}",
                self.path.display()
            );
            output
        }
    }

    impl Drop for GitTestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let _ = self.file.flush();
                let size =
                    std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "Git snapshot test failure log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    fn initialize_test_repo(root: &Path, log: &mut GitTestLog) -> PathBuf {
        let repo = root.join("repo");
        std::fs::create_dir(&repo).expect("create test repository directory");
        log.git_success(&repo, ["init", "--quiet"]);
        log.git_success(&repo, ["config", "user.name", "Snapshot Test"]);
        log.git_success(&repo, ["config", "user.email", "snapshot-test@example.com"]);
        repo
    }

    fn write_test_file(log: &mut GitTestLog, path: &Path, contents: &str) {
        std::fs::write(path, contents).expect("write Git snapshot test file");
        log.record(format!("write {}:\n{contents}", path.display()));
    }

    fn shell_quote(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', "'\"'\"'"))
    }

    fn create_test_snapshot(
        log: &mut GitTestLog,
        provider: &GitProvider,
        repo: &Path,
    ) -> (PathBuf, String) {
        create_test_snapshot_with_options(log, provider, repo, SnapshotOptions::default())
    }

    fn create_test_snapshot_with_options(
        log: &mut GitTestLog,
        provider: &GitProvider,
        repo: &Path,
        options: SnapshotOptions,
    ) -> (PathBuf, String) {
        let shadow_repo = provider.ensure_shadow_repo(repo).unwrap_or_else(|error| {
            panic!(
                "failed to initialize shadow repository: {error}; full log: {}",
                log.path().display()
            )
        });
        log.record(format!("shadow_repo={}", shadow_repo.display()));
        let result =
            provider.create_snapshot_commit(repo, &shadow_repo, Some("regression"), options);
        log.record(format!("create_snapshot_commit={result:?}"));
        let commit = result.unwrap_or_else(|error| {
            panic!(
                "failed to create Git snapshot: {error}; full log: {}",
                log.path().display()
            )
        });
        (shadow_repo, commit)
    }

    fn create_published_test_snapshot(
        log: &mut GitTestLog,
        provider: &GitProvider,
        repo: &Path,
    ) -> SnapshotRef {
        let workspace = PreparedWorkspace {
            exec_path: repo.to_path_buf(),
            working_copy: WorkingCopyMode::InPlace,
            provider: SnapshotProviderKind::Git,
            cleanup_token: format!("git:inplace:{}", repo.display()),
        };
        let snapshot = provider
            .snapshot_now_with_options(
                &workspace,
                Some("cleanup-token-regression"),
                SnapshotOptions::default().retained(),
            )
            .unwrap_or_else(|error| {
                panic!(
                    "failed to publish Git snapshot: {error}; full log: {}",
                    log.path().display()
                )
            });
        log.record(format!("snapshot={snapshot:?}"));
        snapshot
    }

    fn test_workspace(repo: &Path) -> PreparedWorkspace {
        PreparedWorkspace {
            exec_path: repo.to_path_buf(),
            working_copy: WorkingCopyMode::InPlace,
            provider: SnapshotProviderKind::Git,
            cleanup_token: format!("git:inplace:{}", repo.display()),
        }
    }

    fn assert_snapshot_connectivity(
        log: &mut GitTestLog,
        shadow_repo: &Path,
        snapshot: &SnapshotRef,
    ) {
        log.git_success(
            shadow_repo,
            [
                "fsck",
                "--connectivity-only",
                "--strict",
                "--no-dangling",
                snapshot.id.as_str(),
            ],
        );
        let request_spec = format!("{}:recordings/copilot/request.json", snapshot.id);
        let contents = log.git_success(shadow_repo, ["show", request_spec.as_str()]);
        assert_eq!(
            String::from_utf8_lossy(&contents.stdout),
            "recorded request\n",
            "snapshot contains incomplete request data; full log: {}",
            log.path().display()
        );
    }

    fn assert_snapshot_delta_is_shadow_owned(
        log: &mut GitTestLog,
        shadow_repo: &Path,
        snapshots: &[&SnapshotRef],
        new_blob_id: &str,
        base_commit: &str,
    ) {
        let alternates = shadow_repo.join("objects/info/alternates");
        let disabled_alternates = shadow_repo.join("objects/info/alternates.disabled");
        std::fs::rename(&alternates, &disabled_alternates)
            .expect("temporarily disable the primary object alternate");
        log.record(format!(
            "disabled primary alternate {}",
            disabled_alternates.display()
        ));

        for snapshot in snapshots {
            let commit_spec = format!("{}^{{commit}}", snapshot.id);
            let tree_spec = format!("{}^{{tree}}", snapshot.id);
            log.git_success(shadow_repo, ["cat-file", "-e", commit_spec.as_str()]);
            log.git_success(shadow_repo, ["cat-file", "-e", tree_spec.as_str()]);

            let snapshot_ref =
                snapshot.meta.get("snapshot_ref").expect("retained snapshot ref metadata");
            let ref_spec = format!("{snapshot_ref}^{{commit}}");
            let resolved =
                log.git_success(shadow_repo, ["rev-parse", "--verify", ref_spec.as_str()]);
            assert_eq!(
                String::from_utf8_lossy(&resolved.stdout).trim(),
                snapshot.id,
                "retained ref did not resolve to its shadow-owned commit; full log: {}",
                log.path().display()
            );
        }

        let blob_spec = format!("{new_blob_id}^{{blob}}");
        log.git_success(shadow_repo, ["cat-file", "-e", blob_spec.as_str()]);
        let base_lookup = log.run_git(shadow_repo, ["cat-file", "-e", base_commit]);
        assert!(
            !base_lookup.status.success(),
            "the fixture must preserve the intentional alternate dependency for base history; full log: {}",
            log.path().display()
        );

        std::fs::rename(&disabled_alternates, &alternates)
            .expect("restore the primary object alternate");
        log.record(format!(
            "restored primary alternate {}",
            alternates.display()
        ));
    }

    #[test]
    fn concurrent_shadow_initialization_is_atomic_across_provider_instances() {
        let mut log = GitTestLog::new("git-shadow-initialization-atomic");
        let temp = tempfile::tempdir().expect("create Git snapshot regression tempdir");
        let repo = initialize_test_repo(temp.path(), &mut log);
        let request = repo.join("recordings/copilot/request.json");
        std::fs::create_dir_all(request.parent().expect("request parent"))
            .expect("create recording directory");
        write_test_file(&mut log, &request, "initial request\n");
        log.git_success(&repo, ["add", "--all"]);
        log.git_success(&repo, ["commit", "--quiet", "-m", "initial"]);
        let base = log.git_success(&repo, ["rev-parse", "HEAD"]);
        let base_commit = String::from_utf8_lossy(&base.stdout).trim().to_string();
        write_test_file(&mut log, &request, "recorded request\n");
        let hash = log.git_success(
            &repo,
            ["hash-object", "-w", "--", "recordings/copilot/request.json"],
        );
        let object_id = String::from_utf8_lossy(&hash.stdout).trim().to_string();
        let primary_object = repo.join(".git/objects").join(&object_id[..2]).join(&object_id[2..]);
        assert!(
            primary_object.is_file(),
            "expected loose primary object fixture; full log: {}",
            log.path().display()
        );

        let shadow_root = temp.path().join("shadows");
        let worktree_root = temp.path().join("worktrees");
        let first_provider =
            GitProvider::with_config(shadow_root.clone(), worktree_root.clone(), false);
        let second_provider = GitProvider::with_config(shadow_root, worktree_root, false);
        let shadow_repo = first_provider.shadow_repo_path(&repo);
        let staging_root = shadow_repo.with_extension("transaction");
        std::fs::create_dir_all(staging_root.join("stale"))
            .expect("create stale transaction fixture");
        std::fs::write(
            staging_root.join("stale/marker"),
            "abandoned initialization\n",
        )
        .expect("write stale transaction fixture");
        let first_workspace = test_workspace(&repo);
        let second_workspace = test_workspace(&repo);
        let retained = SnapshotOptions::default().retained();

        let log_path = log.path().to_path_buf();
        let first_publish_log = log_path.clone();
        let first_contention_log = log_path.clone();
        let first_done_log = log_path.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let (first_done_tx, first_done_rx) = mpsc::sync_channel(1);
        let first = std::thread::spawn(move || {
            let initialized = first_provider.ensure_shadow_repo_with_hooks(
                &first_workspace.exec_path,
                move || {
                    ready_tx.send(()).unwrap_or_else(|error| {
                        panic!(
                            "failed to signal staged shadow: {error}; full log: {}",
                            first_publish_log.display()
                        )
                    });
                    release_rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|error| {
                        panic!(
                            "timed out waiting to publish staged shadow: {error}; full log: {}",
                            first_publish_log.display()
                        )
                    });
                },
                || {
                    panic!(
                        "the first initializer unexpectedly contended; full log: {}",
                        first_contention_log.display()
                    )
                },
            );
            let result = initialized.and_then(|_| {
                first_provider.snapshot_now_with_options(
                    &first_workspace,
                    Some("first concurrent initializer"),
                    retained,
                )
            });
            first_done_tx.send(result).unwrap_or_else(|error| {
                panic!(
                    "failed to report first snapshot result: {error}; full log: {}",
                    first_done_log.display()
                )
            });
        });
        ready_rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|error| {
            panic!(
                "first provider did not reach pre-publication: {error}; full log: {}",
                log_path.display()
            )
        });
        assert!(
            !shadow_repo.exists(),
            "the final shadow path was visible before complete publication; full log: {}",
            log.path().display()
        );

        let second_publish_log = log_path.clone();
        let second_contention_log = log_path.clone();
        let second_done_log = log_path.clone();
        let (contended_tx, contended_rx) = mpsc::sync_channel(1);
        let (second_done_tx, second_done_rx) = mpsc::sync_channel(1);
        let second = std::thread::spawn(move || {
            let initialized = second_provider.ensure_shadow_repo_with_hooks(
                &second_workspace.exec_path,
                || {
                    panic!(
                        "the second provider attempted initialization; full log: {}",
                        second_publish_log.display()
                    )
                },
                move || {
                    contended_tx.send(()).unwrap_or_else(|error| {
                        panic!(
                            "failed to signal lock contention: {error}; full log: {}",
                            second_contention_log.display()
                        )
                    });
                },
            );
            let result = initialized.and_then(|_| {
                second_provider.snapshot_now_with_options(
                    &second_workspace,
                    Some("second concurrent initializer"),
                    retained,
                )
            });
            second_done_tx.send(result).unwrap_or_else(|error| {
                panic!(
                    "failed to report second snapshot result: {error}; full log: {}",
                    second_done_log.display()
                )
            });
        });
        contended_rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|error| {
            panic!(
                "second provider did not contend on the shadow lock: {error}; full log: {}",
                log_path.display()
            )
        });
        assert!(
            !shadow_repo.exists(),
            "the contending provider observed a partially initialized shadow; full log: {}",
            log.path().display()
        );
        release_tx.send(()).unwrap_or_else(|error| {
            panic!(
                "failed to release atomic publication: {error}; full log: {}",
                log_path.display()
            )
        });

        let first_snapshot = first_done_rx
            .recv_timeout(Duration::from_secs(15))
            .unwrap_or_else(|error| {
                panic!(
                    "first snapshot did not finish: {error}; full log: {}",
                    log_path.display()
                )
            })
            .unwrap_or_else(|error| {
                panic!(
                    "first snapshot failed: {error}; full log: {}",
                    log_path.display()
                )
            });
        let second_snapshot = second_done_rx
            .recv_timeout(Duration::from_secs(15))
            .unwrap_or_else(|error| {
                panic!(
                    "second snapshot did not finish: {error}; full log: {}",
                    log_path.display()
                )
            })
            .unwrap_or_else(|error| {
                panic!(
                    "second snapshot failed: {error}; full log: {}",
                    log_path.display()
                )
            });
        first.join().unwrap_or_else(|_| {
            panic!(
                "first snapshot thread panicked; full log: {}",
                log_path.display()
            )
        });
        second.join().unwrap_or_else(|_| {
            panic!(
                "second snapshot thread panicked; full log: {}",
                log_path.display()
            )
        });
        log.record(format!(
            "shadow_repo={}\nprimary_object={}\nfirst_snapshot={first_snapshot:?}\nsecond_snapshot={second_snapshot:?}",
            shadow_repo.display(),
            primary_object.display()
        ));

        assert!(shadow_repo.is_dir());
        assert!(
            !staging_root.exists(),
            "completed initialization left its transaction directory behind; full log: {}",
            log.path().display()
        );
        std::fs::remove_file(&primary_object).expect("remove dangling primary object");
        assert!(!primary_object.exists());
        assert_snapshot_delta_is_shadow_owned(
            &mut log,
            &shadow_repo,
            &[&first_snapshot, &second_snapshot],
            &object_id,
            &base_commit,
        );
        assert_snapshot_connectivity(&mut log, &shadow_repo, &first_snapshot);
        assert_snapshot_connectivity(&mut log, &shadow_repo, &second_snapshot);
    }

    #[test]
    fn snapshot_staging_retry_is_bounded_and_returns_the_final_error() {
        let mut log = GitTestLog::new("git-staging-retry-bounded");
        let failed_status =
            log.run_git(Path::new(env!("CARGO_MANIFEST_DIR")), ["--invalid-option"]);
        assert!(!failed_status.status.success());
        let failed_status = failed_status.status;

        let mut attempts = 0;
        let final_error = retry_snapshot_staging(|| {
            attempts += 1;
            Err(GitStagingFailure {
                step: GitStagingStep::Add,
                kind: GitStagingFailureKind::Command {
                    status: failed_status,
                    stderr: format!(
                        "fatal: short read while indexing request.json, attempt {attempts}"
                    )
                    .into_bytes(),
                },
            })
        })
        .expect_err("short reads must exhaust the bounded retry loop");
        log.record(format!("attempts={attempts}\nfinal_error={final_error}"));

        assert_eq!(attempts, MAX_SNAPSHOT_STAGING_ATTEMPTS);
        assert!(
            final_error.to_string().contains("attempt 3"),
            "the final attempt's error must be returned; full log: {}",
            log.path().display()
        );
        assert!(!final_error.to_string().contains("attempt 2"));

        let mut non_transient_attempts = 0;
        let non_transient = retry_snapshot_staging(|| {
            non_transient_attempts += 1;
            Err(GitStagingFailure {
                step: GitStagingStep::Add,
                kind: GitStagingFailureKind::Command {
                    status: failed_status,
                    stderr: b"fatal: tracked.txt: clean filter 'broken' failed".to_vec(),
                },
            })
        })
        .expect_err("non-transient errors must be returned immediately");
        log.record(format!(
            "non_transient_attempts={non_transient_attempts}\nnon_transient={non_transient}"
        ));
        assert_eq!(non_transient_attempts, 1);

        let mut wrong_step_attempts = 0;
        let wrong_step = retry_snapshot_staging(|| {
            wrong_step_attempts += 1;
            Err(GitStagingFailure {
                step: GitStagingStep::WriteTree,
                kind: GitStagingFailureKind::Command {
                    status: failed_status,
                    stderr: b"fatal: short read while indexing request.json".to_vec(),
                },
            })
        })
        .expect_err("worktree-race diagnostics outside git add must not be retried");
        log.record(format!(
            "wrong_step_attempts={wrong_step_attempts}\nwrong_step={wrong_step}"
        ));
        assert_eq!(wrong_step_attempts, 1);

        assert!(git_stderr_is_transient_file_race(
            b"error: open(\"request.json\"): No such file or directory"
        ));
        assert!(git_stderr_is_transient_file_race(
            b"error: unable to write repeatedly vanishing file objects/ab/cdef"
        ));
        assert!(!git_stderr_is_transient_file_race(
            b"fatal: No such file or directory"
        ));
        assert!(!git_stderr_is_transient_file_race(
            b"fatal: read error while indexing request.json: Input/output error"
        ));
        assert!(!git_stderr_is_transient_file_race(
            b"fatal: short read (expected 128 bytes, read 64)"
        ));
        assert!(!git_stderr_is_transient_file_race(
            b"clean filter reported short read while indexing request.json"
        ));

        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;

            let sigbus = ExitStatus::from_raw(libc::SIGBUS);
            assert!(
                git_status_is_sigbus(&sigbus),
                "SIGBUS must be retryable; full log: {}",
                log.path().display()
            );

            let mut wrong_step_sigbus_attempts = 0;
            retry_snapshot_staging(|| {
                wrong_step_sigbus_attempts += 1;
                Err(GitStagingFailure {
                    step: GitStagingStep::WriteTree,
                    kind: GitStagingFailureKind::Command {
                        status: sigbus,
                        stderr: Vec::new(),
                    },
                })
            })
            .expect_err("SIGBUS outside git add must not be retried");
            log.record(format!(
                "wrong_step_sigbus_attempts={wrong_step_sigbus_attempts}"
            ));
            assert_eq!(wrong_step_sigbus_attempts, 1);
        }
    }

    /// An untracked path with a required, failing clean filter must not be
    /// opened when snapshots are configured to capture tracked files only.
    #[test]
    fn snapshot_excludes_untracked_filter_while_capturing_changes_and_deletions() {
        let mut log = GitTestLog::new("git-snapshot-excludes-untracked-filter");
        let temp = tempfile::tempdir().expect("create Git snapshot regression tempdir");
        let repo = initialize_test_repo(temp.path(), &mut log);
        let tracked = repo.join("tracked.txt");
        let deleted = repo.join("deleted.txt");
        let untracked = repo.join("untracked.txt");
        let filter_marker = temp.path().join("untracked-filter-read");

        write_test_file(&mut log, &tracked, "tracked before\n");
        write_test_file(&mut log, &deleted, "delete me\n");
        log.git_success(&repo, ["add", "--all"]);
        log.git_success(&repo, ["commit", "--quiet", "-m", "initial"]);

        let filter_command = format!("printf read > {}; exit 97", shell_quote(&filter_marker));
        log.git_success(
            &repo,
            [
                "config",
                "filter.fail-untracked.clean",
                filter_command.as_str(),
            ],
        );
        log.git_success(&repo, ["config", "filter.fail-untracked.required", "true"]);
        write_test_file(
            &mut log,
            &repo.join(".git/info/attributes"),
            "untracked.txt filter=fail-untracked\n",
        );

        write_test_file(&mut log, &tracked, "tracked after\n");
        std::fs::remove_file(&deleted).expect("delete tracked test file");
        log.record(format!("remove {}", deleted.display()));
        write_test_file(&mut log, &untracked, "must stay untracked\n");

        let provider = GitProvider::with_config(
            temp.path().join("shadows"),
            temp.path().join("worktrees"),
            false,
        );
        let (shadow_repo, snapshot) = create_test_snapshot(&mut log, &provider, &repo);

        assert!(
            !filter_marker.exists(),
            "the untracked clean filter was invoked; full log: {}",
            log.path().display()
        );
        let entries = log.git_success(
            &shadow_repo,
            ["ls-tree", "-r", "--name-only", snapshot.as_str()],
        );
        assert_eq!(
            String::from_utf8_lossy(&entries.stdout),
            "tracked.txt\n",
            "snapshot must include the tracked modification and deletion only; full log: {}",
            log.path().display()
        );
        let tracked_spec = format!("{snapshot}:tracked.txt");
        let contents = log.git_success(&shadow_repo, ["show", tracked_spec.as_str()]);
        assert_eq!(
            String::from_utf8_lossy(&contents.stdout),
            "tracked after\n",
            "snapshot contains the wrong tracked content; full log: {}",
            log.path().display()
        );
    }

    /// Full-file snapshots must override a provider's tracked-only default and
    /// retain ignored build output without changing ordinary snapshot policy.
    #[test]
    fn snapshot_all_files_scope_captures_ignored_build_output() {
        let mut log = GitTestLog::new("git-snapshot-all-files-ignored-output");
        let temp = tempfile::tempdir().expect("create Git snapshot regression tempdir");
        let repo = initialize_test_repo(temp.path(), &mut log);
        let ignore_file = repo.join(".gitignore");
        let artifact = repo.join("build").join("flag.txt");

        write_test_file(&mut log, &ignore_file, "build/\n");
        log.git_success(&repo, ["add", ".gitignore"]);
        log.git_success(&repo, ["commit", "--quiet", "-m", "ignore build output"]);
        std::fs::create_dir_all(artifact.parent().expect("artifact parent"))
            .expect("create ignored build directory");
        write_test_file(&mut log, &artifact, "built\n");

        let provider = GitProvider::with_config(
            temp.path().join("shadows"),
            temp.path().join("worktrees"),
            false,
        );
        let (shadow_repo, default_snapshot) = create_test_snapshot(&mut log, &provider, &repo);
        let default_entries = log.git_success(
            &shadow_repo,
            ["ls-tree", "-r", "--name-only", default_snapshot.as_str()],
        );
        assert_eq!(
            String::from_utf8_lossy(&default_entries.stdout),
            ".gitignore\n",
            "provider-default snapshots must remain tracked-only; full log: {}",
            log.path().display()
        );

        let (_, full_snapshot) = create_test_snapshot_with_options(
            &mut log,
            &provider,
            &repo,
            SnapshotOptions::all_files(),
        );
        let full_entries = log.git_success(
            &shadow_repo,
            ["ls-tree", "-r", "--name-only", full_snapshot.as_str()],
        );
        assert_eq!(
            String::from_utf8_lossy(&full_entries.stdout),
            ".gitignore\nbuild/flag.txt\n",
            "full-file snapshot omitted ignored build output; full log: {}",
            log.path().display()
        );
        let artifact_spec = format!("{full_snapshot}:build/flag.txt");
        let artifact_contents = log.git_success(&shadow_repo, ["show", artifact_spec.as_str()]);
        assert_eq!(
            String::from_utf8_lossy(&artifact_contents.stdout),
            "built\n"
        );
    }

    /// A bare-repository write-tree must materialize the staged index without
    /// asking the live worktree to clean a racily clean entry a second time.
    #[test]
    fn snapshot_write_tree_does_not_reopen_staged_tracked_file() {
        let mut log = GitTestLog::new("git-snapshot-write-tree-no-reopen");
        let temp = tempfile::tempdir().expect("create Git snapshot regression tempdir");
        let repo = initialize_test_repo(temp.path(), &mut log);
        let tracked = repo.join("tracked.txt");
        let filter_marker = temp.path().join("tracked-filter-invoked");

        write_test_file(&mut log, &tracked, "tracked before\n");
        log.git_success(&repo, ["add", "--all"]);
        log.git_success(&repo, ["commit", "--quiet", "-m", "initial"]);

        let marker = shell_quote(&filter_marker);
        let filter_command = format!(
            "if test -e {marker}; then printf second-invocation >&2; exit 91; fi; \
             printf invoked > {marker}; cat"
        );
        log.git_success(
            &repo,
            ["config", "filter.once.clean", filter_command.as_str()],
        );
        log.git_success(&repo, ["config", "filter.once.required", "true"]);
        write_test_file(
            &mut log,
            &repo.join(".git/info/attributes"),
            "tracked.txt filter=once\n",
        );

        write_test_file(&mut log, &tracked, "tracked after\n");
        let future_mtime = SystemTime::now() + Duration::from_secs(60 * 60);
        // `set_times` lowers to `SetFileTime` on Windows, which requires the
        // handle to carry FILE_WRITE_ATTRIBUTES; a read-only handle from
        // `File::open` is refused with ERROR_ACCESS_DENIED. `futimens(2)`
        // accepts a read-only descriptor, which is why opening read-only was
        // fine on unix and this only ever failed here. Ask for write access on
        // both platforms — it is equally valid on unix and keeps one code path.
        // Same root cause as the `FlushFileBuffers` fix in
        // `ah-vm/src/orchestrator.rs::sync_staged_artifact` (5e1fb2a8b).
        File::options()
            .read(true)
            .write(true)
            .open(&tracked)
            .expect("open tracked file for timestamp update")
            .set_times(std::fs::FileTimes::new().set_modified(future_mtime))
            .expect("set future tracked-file mtime");
        log.record(format!(
            "set {} mtime to {future_mtime:?} to force a racily clean index entry",
            tracked.display()
        ));

        let provider = GitProvider::with_config(
            temp.path().join("shadows"),
            temp.path().join("worktrees"),
            false,
        );
        let (shadow_repo, snapshot) = create_test_snapshot(&mut log, &provider, &repo);

        let filter_invocations = std::fs::read_to_string(&filter_marker)
            .expect("the staging clean filter must run exactly once");
        log.record(format!("filter_marker={filter_invocations:?}"));
        assert_eq!(
            filter_invocations,
            "invoked",
            "write-tree re-ran the clean filter; full log: {}",
            log.path().display()
        );
        let entries = log.git_success(
            &shadow_repo,
            ["ls-tree", "-r", "--name-only", snapshot.as_str()],
        );
        assert_eq!(String::from_utf8_lossy(&entries.stdout), "tracked.txt\n");
        let tracked_spec = format!("{snapshot}:tracked.txt");
        let contents = log.git_success(&shadow_repo, ["show", tracked_spec.as_str()]);
        assert_eq!(
            String::from_utf8_lossy(&contents.stdout),
            "tracked after\n",
            "snapshot contains the wrong staged content; full log: {}",
            log.path().display()
        );
    }

    /// Produce a *legitimate but non-canonical* spelling of `path` — the kind a
    /// caller (CLI argument, REST payload, another crate that already called
    /// `std::fs::canonicalize`) can realistically hand to the provider.
    ///
    /// * On Windows, `std::fs::canonicalize` yields the extended-length
    ///   `\\?\C:\...` verbatim form. Git cannot parse it, so any provider path
    ///   derived from it by plain `std::fs::canonicalize` is unusable.
    /// * On Unix, a symlinked parent directory plays the same role: it names the
    ///   same object through a spelling that is not the realpath.
    ///
    /// Both spellings must survive the provider unchanged in meaning, and both
    /// must end up as a Git-readable path wherever the provider hands one to a
    /// `git` subprocess.
    fn alternate_path_spelling(path: &Path, link_root: &Path) -> PathBuf {
        #[cfg(windows)]
        {
            let _ = link_root;
            let verbatim = std::fs::canonicalize(path).expect("canonicalize path");
            assert!(
                verbatim.as_os_str().to_string_lossy().starts_with(r"\\?\"),
                "std::fs::canonicalize no longer returns the Windows verbatim form; \
                 this regression test needs a new way to produce one"
            );
            verbatim
        }
        #[cfg(unix)]
        {
            let real_parent = path.parent().expect("path has a parent");
            let name = path.file_name().expect("path has a file name");
            std::os::unix::fs::symlink(real_parent, link_root)
                .expect("create symlinked parent directory");
            link_root.join(name)
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = link_root;
            path.to_path_buf()
        }
    }

    /// Assert that `path` is *already* the fully resolved realpath, spelled in
    /// the ordinary (non-verbatim) form that `git` can parse.
    ///
    /// This is the property both halves of the fix must hold, and it fails for
    /// each way of getting it wrong:
    ///
    /// * A path left in Windows verbatim form (`std::fs::canonicalize`) trips
    ///   the prefix check.
    /// * A path that was never resolved, or only *lexically* normalized (`..`
    ///   stripped without consulting the filesystem), still contains symlink
    ///   components, so it differs from its own realpath — this is what makes
    ///   the assertion bite on Unix, where there is no verbatim form at all.
    ///
    /// `dunce::canonicalize` is used here as an independent oracle: it is
    /// `std::fs::canonicalize` plus the verbatim-prefix strip, and on non-Windows
    /// targets it *is* `std::fs::canonicalize`.
    fn assert_already_fully_resolved(log: &GitTestLog, label: &str, path: &Path) {
        assert!(
            !path.to_string_lossy().starts_with(r"\\?\"),
            "{label} must not carry a Windows verbatim prefix, got {}; full log: {}",
            path.display(),
            log.path().display()
        );
        let realpath = dunce::canonicalize(path).unwrap_or_else(|error| {
            panic!(
                "{label} {} could not be resolved: {error}; full log: {}",
                path.display(),
                log.path().display()
            )
        });
        assert_eq!(
            realpath,
            path,
            "{label} must already be the fully resolved realpath; full log: {}",
            log.path().display()
        );
    }

    /// Regression: every path the provider hands to `git` must be canonicalized
    /// through [`canonicalize_for_git`], never `std::fs::canonicalize`.
    ///
    /// The provider is driven with a non-canonical-but-valid spelling of the
    /// repository path (see [`alternate_path_spelling`]) and must still produce
    /// a working snapshot. This pins two distinct requirements that a naive fix
    /// would break in opposite directions:
    ///
    /// * The paths must be *fully resolved* — on Unix the symlinked repo path
    ///   would otherwise leak into `objects/info/alternates` and into
    ///   `validate_shadow_repo`'s comparison against the canonicalized alternate
    ///   entry, so simply deleting the canonicalization fails here.
    /// * The resolved paths must remain *Git-readable* — on Windows
    ///   `std::fs::canonicalize` returns `\\?\C:\...`, which Git rejects. Passing
    ///   it as `GIT_OBJECT_DIRECTORY` makes `git read-tree` fail with
    ///   `fatal: failed to unpack tree object <sha>` (exit 128), which is exactly
    ///   how this defect surfaced in the starting-points CLI suite.
    #[test]
    fn snapshot_paths_handed_to_git_are_resolved_and_git_readable() {
        let mut log = GitTestLog::new("git-snapshot-paths-are-git-readable");
        let temp = tempfile::tempdir().expect("create Git snapshot regression tempdir");
        let real_root = temp.path().join("real");
        std::fs::create_dir(&real_root).expect("create real repository root");
        let repo = initialize_test_repo(&real_root, &mut log);
        write_test_file(&mut log, &repo.join("tracked.txt"), "tracked before\n");
        log.git_success(&repo, ["add", "--all"]);
        log.git_success(&repo, ["commit", "--quiet", "-m", "initial"]);
        write_test_file(&mut log, &repo.join("tracked.txt"), "tracked after\n");

        let repo_as_given = alternate_path_spelling(&repo, &temp.path().join("link"));
        log.record(format!("repo_as_given={}", repo_as_given.display()));

        let provider = GitProvider::with_config(
            temp.path().join("shadows"),
            temp.path().join("worktrees"),
            false,
        );
        // The failure this pins happens inside `create_snapshot_commit` ->
        // `stage_snapshot_tree_once`, which is what `create_test_snapshot` runs.
        let (shadow_repo, snapshot) = create_test_snapshot(&mut log, &provider, &repo_as_given);

        // The alternates file is parsed by Git, so it must never carry a
        // Windows verbatim prefix, and it must name the repository's *real*
        // object store rather than the spelling the caller happened to use.
        let alternates_file = shadow_repo.join("objects/info/alternates");
        let alternates =
            std::fs::read_to_string(&alternates_file).expect("read shadow alternates file");
        log.record(format!("alternates={alternates:?}"));
        let alternate_entry = Path::new(alternates.trim());
        assert_already_fully_resolved(&log, "shadow alternates entry", alternate_entry);
        assert_eq!(
            std::fs::canonicalize(alternate_entry).expect("resolve alternate entry"),
            std::fs::canonicalize(repo.join(".git/objects")).expect("resolve repo objects"),
            "shadow alternates must resolve to the repository's real object store; full log: {}",
            log.path().display()
        );

        // Proves the alternate is actually usable by Git: the base commit lives
        // only in the primary repository's object store, and the snapshot commit
        // is only reachable if Git could follow the alternate.
        log.git_success(&shadow_repo, ["cat-file", "-t", snapshot.as_str()]);
        let entries = log.git_success(
            &shadow_repo,
            ["ls-tree", "-r", "--name-only", snapshot.as_str()],
        );
        assert_eq!(
            String::from_utf8_lossy(&entries.stdout),
            "tracked.txt\n",
            "snapshot must contain the tracked file; full log: {}",
            log.path().display()
        );
        let tracked_spec = format!("{snapshot}:tracked.txt");
        let contents = log.git_success(&shadow_repo, ["show", tracked_spec.as_str()]);
        assert_eq!(
            String::from_utf8_lossy(&contents.stdout),
            "tracked after\n",
            "snapshot must capture the uncommitted modification; full log: {}",
            log.path().display()
        );
    }

    /// [`canonicalize_for_git`] must resolve as thoroughly as
    /// `std::fs::canonicalize` while producing a spelling `git` accepts.
    ///
    /// The `git read-tree` round-trip at the end is the load-bearing part: it
    /// runs a real `git` process against the returned path used as
    /// `GIT_OBJECT_DIRECTORY`, which is the exact call that fails when the path
    /// is left in Windows verbatim form.
    #[test]
    fn canonicalize_for_git_resolves_fully_and_git_accepts_the_result() {
        let mut log = GitTestLog::new("git-canonicalize-for-git");
        let temp = tempfile::tempdir().expect("create canonicalize regression tempdir");
        let real_root = temp.path().join("real");
        std::fs::create_dir(&real_root).expect("create real root");
        let repo = initialize_test_repo(&real_root, &mut log);
        write_test_file(&mut log, &repo.join("tracked.txt"), "tracked\n");
        log.git_success(&repo, ["add", "--all"]);
        log.git_success(&repo, ["commit", "--quiet", "-m", "initial"]);
        let head = log.git_success(&repo, ["rev-parse", "HEAD"]);
        let head = String::from_utf8_lossy(&head.stdout).trim().to_string();

        let objects_as_given =
            alternate_path_spelling(&repo.join(".git/objects"), &temp.path().join("link"));
        // A non-normalized spelling must be resolved, not merely made absolute.
        let objects_as_given = objects_as_given.join("..").join("objects");
        log.record(format!("objects_as_given={}", objects_as_given.display()));

        let resolved = canonicalize_for_git(&objects_as_given).expect("canonicalize for git");
        log.record(format!("resolved={}", resolved.display()));

        assert!(
            resolved.is_absolute(),
            "canonicalize_for_git must return an absolute path, got {}; full log: {}",
            resolved.display(),
            log.path().display()
        );
        assert!(
            !resolved.components().any(|component| matches!(
                component,
                std::path::Component::CurDir | std::path::Component::ParentDir
            )),
            "canonicalize_for_git must resolve `.`/`..`, got {}; full log: {}",
            resolved.display(),
            log.path().display()
        );
        // No verbatim prefix, and no unresolved symlink components. The second
        // half is what makes this bite on Unix: a lexical normalizer would strip
        // the `..` above while leaving the symlinked parent in place.
        assert_already_fully_resolved(&log, "canonicalize_for_git result", &resolved);
        // Resolution must also land on the *same object* as `std::fs::canonicalize`
        // — the only permitted difference is the spelling of the prefix.
        assert_eq!(
            std::fs::canonicalize(&resolved).expect("re-canonicalize resolved path"),
            std::fs::canonicalize(&objects_as_given).expect("canonicalize given path"),
            "canonicalize_for_git must resolve to the same object as std::fs::canonicalize; \
             full log: {}",
            log.path().display()
        );

        // Finally, prove `git` itself accepts the result. `read-tree` with an
        // external object directory is precisely the operation that fails on a
        // verbatim path with `fatal: failed to unpack tree object <sha>`.
        let index = temp.path().join("index");
        let read_tree = GitProvider::git_command()
            .args(["read-tree", head.as_str()])
            .current_dir(&repo)
            .env("GIT_INDEX_FILE", &index)
            .env("GIT_OBJECT_DIRECTORY", &resolved)
            .env("LC_ALL", "C")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .expect("run git read-tree");
        log.record(format!(
            "read-tree status={} stderr={}",
            read_tree.status,
            String::from_utf8_lossy(&read_tree.stderr)
        ));
        assert!(
            read_tree.status.success(),
            "git rejected GIT_OBJECT_DIRECTORY={}: {}; full log: {}",
            resolved.display(),
            String::from_utf8_lossy(&read_tree.stderr).trim(),
            log.path().display()
        );
    }

    /// Verifies that GitProvider is created with correct kind.
    #[test]
    fn test_git_provider_creation() {
        let provider = GitProvider::new();
        assert_eq!(provider.kind(), SnapshotProviderKind::Git);
    }

    /// Verifies Git invocations cannot spawn automatic maintenance helpers.
    #[test]
    fn test_git_command_disables_auto_maintenance() {
        let mut log = GitTestLog::new("git-command-sanitizes-repository-environment");
        let command = GitProvider::git_command();
        log.record(format!("command={command:?}"));

        assert_eq!(command.get_program().to_string_lossy(), "git");

        let args: Vec<_> =
            command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        let expected_args: Vec<_> =
            GitProvider::git_runtime_config_args().into_iter().map(str::to_string).collect();
        assert_eq!(args, expected_args);

        let terminal_prompt = command
            .get_envs()
            .find_map(|(key, value)| {
                (key == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT"))
                    .then(|| value.map(|value| value.to_string_lossy().into_owned()))
            })
            .flatten();
        assert_eq!(terminal_prompt.as_deref(), Some("0"));

        for variable in GIT_REPOSITORY_ENVIRONMENT {
            let configured = command
                .get_envs()
                .find(|(key, _)| key == &std::ffi::OsStr::new(variable))
                .map(|(_, value)| value);
            assert_eq!(
                configured,
                Some(None),
                "{variable} must be removed from every Git subprocess; full log: {}",
                log.path().display()
            );
        }
    }

    #[test]
    fn test_git_snapshot_presence_requires_exact_retained_ref() {
        let mut log = GitTestLog::new("git-snapshot-presence-requires-exact-retained-ref");
        let temp = tempfile::tempdir().expect("create Git presence tempdir");
        let repo = initialize_test_repo(temp.path(), &mut log);
        write_test_file(&mut log, &repo.join("tracked.txt"), "tracked\n");
        log.git_success(&repo, ["add", "--", "tracked.txt"]);
        log.git_success(&repo, ["commit", "--quiet", "-m", "initial"]);
        let provider = GitProvider::with_config(
            temp.path().join("shadows"),
            temp.path().join("worktrees"),
            false,
        );
        let snapshot = create_published_test_snapshot(&mut log, &provider, &repo);

        let present = provider.snapshot_presence(&snapshot);
        log.record(format!("present_result={present:?}"));
        assert_eq!(
            present.unwrap_or_else(|error| {
                panic!(
                    "presence probe failed: {error}; full log: {}",
                    log.path().display()
                )
            }),
            SnapshotPresence::Present,
            "full log: {}",
            log.path().display()
        );

        let shadow_repo = Path::new(snapshot.meta.get("shadow_repo").expect("shadow repo"));
        let snapshot_ref = snapshot.meta.get("snapshot_ref").expect("snapshot ref");
        log.git_success(
            shadow_repo,
            [
                "update-ref",
                "-d",
                snapshot_ref.as_str(),
                snapshot.id.as_str(),
            ],
        );
        let missing = provider.snapshot_presence(&snapshot);
        log.record(format!("missing_result={missing:?}"));
        assert_eq!(
            missing.unwrap_or_else(|error| {
                panic!(
                    "missing probe failed: {error}; full log: {}",
                    log.path().display()
                )
            }),
            SnapshotPresence::Missing,
            "full log: {}",
            log.path().display()
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_git_snapshot_presence_rejects_option_selector_and_symlink_repo() {
        let mut log =
            GitTestLog::new("git-snapshot-presence-rejects-option-selector-and-symlink-repo");
        let temp = tempfile::tempdir().expect("create Git presence hardening tempdir");
        let repo = initialize_test_repo(temp.path(), &mut log);
        write_test_file(&mut log, &repo.join("tracked.txt"), "tracked\n");
        log.git_success(&repo, ["add", "--", "tracked.txt"]);
        log.git_success(&repo, ["commit", "--quiet", "-m", "initial"]);
        let provider = GitProvider::with_config(
            temp.path().join("shadows"),
            temp.path().join("worktrees"),
            false,
        );
        let snapshot = create_published_test_snapshot(&mut log, &provider, &repo);

        let mut option_snapshot = snapshot.clone();
        option_snapshot.id = "--help".to_string();
        let option_error = provider
            .snapshot_presence(&option_snapshot)
            .expect_err("option-shaped commit selector must be rejected before Git invocation");
        log.record(format!("option_error={option_error}"));
        assert!(
            option_error.to_string().contains("invalid commit hash"),
            "unexpected option rejection; full log: {}",
            log.path().display()
        );

        // Legacy persisted paths may name a parent directory through a
        // symlink. Accept that alias only when it resolves to the configured
        // shadow root; the final repository component remains non-followable.
        let shadow_repo = PathBuf::from(snapshot.meta.get("shadow_repo").expect("shadow repo"));
        let shadow_root_alias = temp.path().join("shadow-root-alias");
        std::os::unix::fs::symlink(temp.path().join("shadows"), &shadow_root_alias)
            .expect("create legacy shadow-root alias");
        let mut legacy_snapshot = snapshot.clone();
        legacy_snapshot.meta.insert(
            "shadow_repo".to_string(),
            shadow_root_alias
                .join(shadow_repo.file_name().expect("shadow repo key"))
                .to_string_lossy()
                .into_owned(),
        );
        let legacy_present = provider.snapshot_presence(&legacy_snapshot);
        log.record(format!("legacy_parent_alias_result={legacy_present:?}"));
        assert_eq!(
            legacy_present.expect("legacy parent alias must remain compatible"),
            SnapshotPresence::Present,
            "full log: {}",
            log.path().display()
        );

        let shadow_repo = PathBuf::from(snapshot.meta.get("shadow_repo").expect("shadow repo"));
        let relocated_repo = shadow_repo.with_extension("relocated");
        std::fs::rename(&shadow_repo, &relocated_repo).expect("relocate real shadow repository");
        std::os::unix::fs::symlink(&relocated_repo, &shadow_repo)
            .expect("replace persisted shadow path with symlink");
        let symlink_error = provider
            .snapshot_presence(&snapshot)
            .expect_err("symlink shadow repository must not prove presence or absence");
        log.record(format!("symlink_error={symlink_error}"));
        assert!(
            symlink_error.to_string().contains("is a symlink"),
            "unexpected symlink rejection; full log: {}",
            log.path().display()
        );

        let dangling_target = temp.path().join("missing-shadow-parent");
        let dangling_alias = temp.path().join("dangling-shadow-parent");
        std::os::unix::fs::symlink(&dangling_target, &dangling_alias)
            .expect("create dangling shadow parent alias");
        let mut dangling_snapshot = snapshot.clone();
        dangling_snapshot.meta.insert(
            "shadow_repo".to_string(),
            dangling_alias
                .join(shadow_repo.file_name().expect("shadow repo key"))
                .to_string_lossy()
                .into_owned(),
        );
        let dangling_error = provider
            .snapshot_presence(&dangling_snapshot)
            .expect_err("dangling shadow parent must be operational uncertainty");
        log.record(format!("dangling_parent_error={dangling_error}"));
        assert!(
            dangling_error
                .to_string()
                .contains("Cannot resolve Git shadow repository parent"),
            "dangling parent must fail before final-component absence is classified; full log: {}",
            log.path().display()
        );
    }

    /// Verifies that non-git paths report zero capability score.
    #[test]
    fn test_git_capabilities_on_non_git_path() {
        // Use an isolated tempdir rather than `/tmp` itself: a stray test
        // can leave a `/tmp/.git` directory behind, and `git rev-parse
        // --git-dir -C /tmp` happily reports success against it. The
        // contract under test is "if there is no .git in or above this
        // path, capabilities.score is 0" — that needs a guaranteed-clean
        // directory.
        let temp_dir = tempfile::TempDir::new().expect("create tempdir");
        let provider = GitProvider::new();
        let capabilities = provider.detect_capabilities(temp_dir.path());

        // On a non-git path, should have low score
        assert_eq!(capabilities.kind, SnapshotProviderKind::Git);
        assert_eq!(capabilities.score, 0);
        assert!(!capabilities.supports_cow_overlay);
    }

    /// Verifies that InPlace workspace mode succeeds without a real git repo.
    #[test]
    fn test_git_inplace_workspace_creation() {
        let provider = GitProvider::new();
        let repo_path = Path::new("/tmp/test_repo");

        let result = provider.prepare_writable_workspace(repo_path, WorkingCopyMode::InPlace);

        // Should succeed even without git repo
        assert!(result.is_ok());
        let ws = result.unwrap();
        assert_eq!(ws.working_copy, WorkingCopyMode::InPlace);
        assert_eq!(ws.provider, SnapshotProviderKind::Git);
        assert!(ws.cleanup_token.starts_with("git:inplace:"));
    }

    /// Verifies that Worktree mode fails without a real git repo.
    #[test]
    fn test_git_worktree_mode_not_implemented() {
        let provider = GitProvider::new();
        let repo_path = Path::new("/tmp/test_repo");

        let result = provider.prepare_writable_workspace(repo_path, WorkingCopyMode::Worktree);

        // Should fail without a real git repo
        assert!(result.is_err());
    }

    /// Verifies that Auto mode falls back to Worktree and fails without a repo.
    #[test]
    fn test_git_auto_mode_falls_back_to_worktree() {
        let provider = GitProvider::new();
        let repo_path = Path::new("/tmp/test_repo");

        let result = provider.prepare_writable_workspace(repo_path, WorkingCopyMode::Isolated);

        // Should fail (same as worktree without real repo)
        assert!(result.is_err());
    }

    /// Verifies that cleanup rejects tokens with invalid format.
    #[test]
    fn test_cleanup_invalid_token() {
        let provider = GitProvider::new();
        let result = provider.cleanup("invalid:token");

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Invalid Git cleanup token"));
    }

    /// Verifies that cleanup succeeds for inplace tokens (no-op).
    #[test]
    fn test_cleanup_inplace_token() {
        let provider = GitProvider::new();
        let result = provider.cleanup("git:inplace:/some/path");

        // Should succeed (no-op)
        assert!(result.is_ok());
    }

    /// Regression: forged cleanup tokens must not escape the managed
    /// worktree cache and remove arbitrary directories.
    #[test]
    fn test_cleanup_rejects_path_traversal_worktree_token() {
        let temp = tempfile::tempdir().expect("temp dir");
        let worktree_dir = temp.path().join("cache").join("git-worktrees");
        let shadow_dir = temp.path().join("cache").join("git-shadows");
        let victim = temp.path().join("victim_main");
        std::fs::create_dir_all(&worktree_dir).expect("worktree dir");
        std::fs::create_dir_all(&shadow_dir).expect("shadow dir");
        std::fs::create_dir_all(&victim).expect("victim dir");
        std::fs::write(victim.join("keep.txt"), "do not delete").expect("victim file");

        let provider = GitProvider::with_config(shadow_dir, worktree_dir, false);
        let result = provider.cleanup("git:worktree:../victim:main");

        assert!(
            result.is_err(),
            "cleanup must reject traversal-bearing git worktree tokens"
        );
        assert!(
            victim.join("keep.txt").exists(),
            "cleanup must not delete directories outside the managed worktree cache"
        );
    }

    #[test]
    fn test_git_snapshot_cleanup_rejects_traversal_token() {
        let mut log = GitTestLog::new("git-snapshot-cleanup-rejects-traversal-token");
        let temp = tempfile::tempdir().expect("create cleanup-token tempdir");
        let shadow_root = temp.path().join("shadows");
        let worktree_root = temp.path().join("worktrees");
        let victim = temp.path().join("victim");
        std::fs::create_dir_all(&shadow_root).expect("create shadow root");
        std::fs::create_dir_all(&victim).expect("create victim directory");
        write_test_file(&mut log, &victim.join("keep.txt"), "keep\n");
        let provider = GitProvider::with_config(shadow_root, worktree_root, false);
        let token = format!("git:snapshot:../victim:snapshot-id:{}", "a".repeat(40));

        let error = provider
            .cleanup(&token)
            .expect_err("traversal-bearing snapshot token must be rejected");
        log.record(format!("cleanup_error={error}"));
        assert!(
            error.to_string().contains("unsafe shadow_key component"),
            "unexpected traversal rejection; full log: {}",
            log.path().display()
        );
        assert!(
            victim.join("keep.txt").is_file(),
            "cleanup escaped the configured shadow root; full log: {}",
            log.path().display()
        );
    }

    #[test]
    fn test_git_snapshot_cleanup_rejects_wrong_expected_commit() {
        let mut log = GitTestLog::new("git-snapshot-cleanup-rejects-wrong-expected-commit");
        let temp = tempfile::tempdir().expect("create cleanup-token tempdir");
        let repo = initialize_test_repo(temp.path(), &mut log);
        write_test_file(&mut log, &repo.join("tracked.txt"), "tracked\n");
        log.git_success(&repo, ["add", "tracked.txt"]);
        log.git_success(&repo, ["commit", "--quiet", "-m", "initial"]);
        let provider = GitProvider::with_config(
            temp.path().join("shadows"),
            temp.path().join("worktrees"),
            false,
        );
        let snapshot = create_published_test_snapshot(&mut log, &provider, &repo);
        let token = snapshot.meta.get("cleanup_token").expect("snapshot cleanup token");
        let (shadow_key, snapshot_ref_id, expected_commit) =
            GitProvider::parse_snapshot_cleanup_token(token).expect("parse generated token");
        let wrong_commit = "0".repeat(expected_commit.len());
        let forged = format!("git:snapshot:{shadow_key}:{snapshot_ref_id}:{wrong_commit}");

        let error = provider
            .cleanup(&forged)
            .expect_err("wrong expected commit must not authorize deletion");
        log.record(format!("cleanup_error={error}"));
        assert!(
            error.to_string().contains("Refusing to delete Git snapshot ref"),
            "unexpected compare-and-delete rejection; full log: {}",
            log.path().display()
        );

        let shadow_repo = Path::new(snapshot.meta.get("shadow_repo").expect("shadow repo"));
        let snapshot_ref = snapshot.meta.get("snapshot_ref").expect("snapshot ref");
        let commit_ref = format!("{snapshot_ref}^{{commit}}");
        let lookup = log.run_git(
            shadow_repo,
            [
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &commit_ref,
            ],
        );
        assert!(
            lookup.status.success(),
            "wrong token deleted the exact ref; full log: {}",
            log.path().display()
        );
        assert_eq!(
            String::from_utf8_lossy(&lookup.stdout).trim(),
            snapshot.id,
            "wrong token changed the exact ref; full log: {}",
            log.path().display()
        );
    }

    #[test]
    fn test_git_snapshot_cleanup_rejects_malformed_token() {
        let mut log = GitTestLog::new("git-snapshot-cleanup-rejects-malformed-token");
        let temp = tempfile::tempdir().expect("create cleanup-token tempdir");
        let provider = GitProvider::with_config(
            temp.path().join("shadows"),
            temp.path().join("worktrees"),
            false,
        );
        let malformed = [
            "git:snapshot",
            "git:snapshot:shadow:ref:not-hex",
            "git:snapshot:shadow:ref:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "git:snapshot:shadow:ref:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa:extra",
            "git:snapshot:shadow:ref.with.dot:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ];

        for token in malformed {
            let error = provider
                .cleanup(token)
                .expect_err("malformed snapshot cleanup token must be rejected");
            log.record(format!("token={token}\ncleanup_error={error}"));
            assert!(
                error.to_string().contains("Invalid Git snapshot cleanup token"),
                "unexpected malformed-token rejection; full log: {}",
                log.path().display()
            );
        }
    }

    #[test]
    fn test_git_snapshot_cleanup_is_idempotent_when_ref_absent() {
        let mut log = GitTestLog::new("git-snapshot-cleanup-idempotent-absent-ref");
        let temp = tempfile::tempdir().expect("create cleanup-token tempdir");
        let repo = initialize_test_repo(temp.path(), &mut log);
        write_test_file(&mut log, &repo.join("tracked.txt"), "tracked\n");
        log.git_success(&repo, ["add", "tracked.txt"]);
        log.git_success(&repo, ["commit", "--quiet", "-m", "initial"]);
        let provider = GitProvider::with_config(
            temp.path().join("shadows"),
            temp.path().join("worktrees"),
            false,
        );
        let snapshot = create_published_test_snapshot(&mut log, &provider, &repo);
        let token = snapshot.meta.get("cleanup_token").expect("snapshot cleanup token");
        let shadow_repo = Path::new(snapshot.meta.get("shadow_repo").expect("shadow repo"));
        let snapshot_ref = snapshot.meta.get("snapshot_ref").expect("snapshot ref");

        provider.cleanup(token).unwrap_or_else(|error| {
            panic!(
                "initial exact cleanup failed: {error}; full log: {}",
                log.path().display()
            )
        });
        let commit_ref = format!("{snapshot_ref}^{{commit}}");
        let absent = log.run_git(
            shadow_repo,
            [
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &commit_ref,
            ],
        );
        assert_eq!(
            absent.status.code(),
            Some(1),
            "exactly absent refs must report Git status 1, never an accepted status 128; full log: {}",
            log.path().display()
        );
        assert!(
            absent.stdout.is_empty(),
            "full log: {}",
            log.path().display()
        );
        assert!(
            absent.stderr.is_empty(),
            "full log: {}",
            log.path().display()
        );

        provider.cleanup(token).unwrap_or_else(|error| {
            panic!(
                "idempotent exact cleanup failed: {error}; full log: {}",
                log.path().display()
            )
        });
        log.record("second_cleanup=success");
    }

    #[test]
    fn test_git_snapshot_default_does_not_publish_retained_cleanup_ref() {
        let mut log = GitTestLog::new("git-snapshot-default-has-no-retained-cleanup-ref");
        let temp = tempfile::tempdir().expect("create snapshot-ownership tempdir");
        let repo = initialize_test_repo(temp.path(), &mut log);
        write_test_file(&mut log, &repo.join("tracked.txt"), "tracked\n");
        log.git_success(&repo, ["add", "tracked.txt"]);
        log.git_success(&repo, ["commit", "--quiet", "-m", "initial"]);
        let provider = GitProvider::with_config(
            temp.path().join("shadows"),
            temp.path().join("worktrees"),
            false,
        );
        let workspace = PreparedWorkspace {
            exec_path: repo.clone(),
            working_copy: WorkingCopyMode::InPlace,
            provider: SnapshotProviderKind::Git,
            cleanup_token: format!("git:inplace:{}", repo.display()),
        };

        let snapshot = provider
            .snapshot_now(&workspace, Some("ordinary-session-snapshot"))
            .unwrap_or_else(|error| {
                panic!(
                    "ordinary Git snapshot failed: {error}; full log: {}",
                    log.path().display()
                )
            });
        log.record(format!("snapshot={snapshot:?}"));
        assert!(
            !snapshot.meta.contains_key("cleanup_token")
                && !snapshot.meta.contains_key("snapshot_ref"),
            "ordinary snapshots must not transfer retained-ref ownership; full log: {}",
            log.path().display()
        );

        let shadow_repo = Path::new(snapshot.meta.get("shadow_repo").expect("shadow repo"));
        let refs = log.git_success(
            shadow_repo,
            [
                "for-each-ref",
                "--format=%(refname)",
                "refs/agent-harbor/snapshots/",
            ],
        );
        assert!(
            refs.stdout.is_empty(),
            "ordinary snapshot leaked a retained ref; full log: {}",
            log.path().display()
        );
    }

    /// Verifies that generated unique IDs are distinct and contain process ID.
    #[test]
    fn test_generate_unique_id() {
        let id1 = ah_fs_snapshots_traits::generate_unique_id();
        let id2 = ah_fs_snapshots_traits::generate_unique_id();

        // IDs should be different
        assert_ne!(id1, id2);

        // Should contain process ID
        let pid = std::process::id().to_string();
        assert!(id1.contains(&pid));
    }

    /// Verifies that shadow_repo_path returns deterministic results for same input.
    #[test]
    fn test_shadow_repo_path_deterministic() {
        let provider = GitProvider::new();
        let repo_path = Path::new("/tmp/test_repo");

        let path1 = provider.shadow_repo_path(repo_path);
        let path2 = provider.shadow_repo_path(repo_path);

        // Should be deterministic for the same path
        assert_eq!(path1, path2);
    }

    /// Verifies that diagnostic metadata always includes structural keys
    /// even when the path is not a git repository.
    #[test]
    fn test_collect_diagnostic_metadata_non_git_dir() {
        let provider = GitProvider::new();
        let metadata = provider.collect_diagnostic_metadata(Path::new("/tmp"));

        // Should always have shadow_repo_path and worktrees_directory
        assert!(
            metadata.contains_key("shadow_repo_path"),
            "metadata should include shadow_repo_path"
        );
        assert!(
            metadata.contains_key("worktrees_directory"),
            "metadata should include worktrees_directory"
        );
        assert!(
            metadata.contains_key("shadow_repo_exists"),
            "metadata should include shadow_repo_exists"
        );
        // Shadow repo should not exist for an arbitrary path
        assert_eq!(metadata.get("shadow_repo_exists").unwrap(), "false");

        // If git is installed, git_version should be present
        if GitProvider::git_available() {
            assert!(
                metadata.contains_key("git_version"),
                "metadata should include git_version when git is available"
            );
            assert!(
                metadata.get("git_version").unwrap().contains("git version"),
                "git_version should contain 'git version' prefix"
            );
        }
    }

    /// Verifies that detect_repo_state returns "unknown" for non-git paths.
    #[test]
    fn test_detect_repo_state_non_git_dir() {
        // Isolated tempdir, not `/tmp`: see comment in
        // test_git_capabilities_on_non_git_path.
        let temp_dir = tempfile::TempDir::new().expect("create tempdir");
        let provider = GitProvider::new();
        let state = provider.detect_repo_state(temp_dir.path());
        assert_eq!(state, "unknown");
    }

    /// Verifies that detect_capabilities returns empty metadata for non-viable paths
    /// (score 0) and populated metadata for viable paths.
    #[test]
    fn test_detect_capabilities_metadata_for_non_git_path() {
        // Isolated tempdir, not `/tmp`: see comment in
        // test_git_capabilities_on_non_git_path.
        let temp_dir = tempfile::TempDir::new().expect("create tempdir");
        let provider = GitProvider::new();
        let capabilities = provider.detect_capabilities(temp_dir.path());

        // Non-git path should have score 0 and empty metadata
        assert_eq!(capabilities.score, 0);
        assert!(
            capabilities.metadata.is_empty(),
            "non-viable provider should not populate metadata"
        );
    }
}
