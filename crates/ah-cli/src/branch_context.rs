// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The branch context: the environment a command running "inside a branch" sees,
//! and the launcher that puts it there.
//!
//! `specs/Composable-Branch-Agent-Workflow.md` §"Branch context" defines what
//! being inside a branch means — `AH_BRANCH_ID`, `AH_BRANCH_PATH`,
//! `AH_SNAPSHOT_PROVIDER`, and a working directory at the branch path — and
//! `ah branch exec <BRANCH> -- CMD` / `ah branch enter <BRANCH>` are the two
//! commands that establish it. `ah branch create --exec` and the `[branch]`
//! lifecycle hooks establish the same context, so all four go through this one
//! module: a command that behaved differently depending on which entry point
//! started it would make the branch context unusable as a contract.
//!
//! ## Path preservation
//!
//! For a `cow-overlay` branch the provider puts the working copy somewhere else
//! entirely (a ZFS clone mounts under `/tmp/ah-zfs-clones/…`). Running there
//! would change every absolute path the command sees, which invalidates build
//! caches, compiler artifacts, `.git` paths recorded in tooling, and anything
//! else that remembers where the repository is.
//! `specs/FS-Snapshots/FS-Snapshots-Overview.md` therefore requires the opposite:
//! "mount/bind so the agent sees the workspace at the original repo path with CoW
//! isolation … on Linux we use ZFS/Btrfs for CoW and namespaces/binds for path
//! preservation."
//!
//! That machinery already exists and is what `ah agent sandbox` uses
//! ([`sandbox_core::AgentHarborFsOverlayConfig`], applied by
//! `sandbox-core`'s `mount_agentharborfs_overlay`, configured for ZFS/Btrfs in
//! `crate::sandbox`). This module calls it, in its
//! [`MountNamespaceScope::PathPreservingViewOnly`] mode — the branch is
//! *filesystem* isolation, and process isolation stays the separate, composable
//! `ah agent sandbox` layer the same spec describes under "Stacking".
//!
//! ## `AH_BRANCH_PATH` vs `AH_BRANCH_EXEC_PATH`
//!
//! Inside a path-preserved view these two are genuinely different facts, and
//! consumers need both:
//!
//! - `AH_BRANCH_PATH` (the spec name) is where the branch's working copy is
//!   **visible** — the original repository path, and the command's cwd. Anything
//!   reasoning about "where am I working" uses this.
//! - `AH_BRANCH_EXEC_PATH` (historically the only name) keeps its literal
//!   meaning: where the **provider** created the working copy. A snapshot taken
//!   from inside the view must resolve *that* path, or it would resolve the
//!   source dataset through the host mount table and snapshot the branch's
//!   parent instead of the branch.
//!
//! They are equal for every branch that is not bound over its source (worktree,
//! in-place, and any host where a path-preserving view cannot be built), which
//! is why the historical single-value readers keep working.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

/// `AH_BRANCH_ID` — the provider-agnostic branch id (spec).
pub const ENV_BRANCH_ID: &str = "AH_BRANCH_ID";
/// `AH_BRANCH_PATH` — where the branch working copy is visible (spec).
pub const ENV_BRANCH_PATH: &str = "AH_BRANCH_PATH";
/// `AH_SNAPSHOT_PROVIDER` — the provider that created the branch (spec).
pub const ENV_SNAPSHOT_PROVIDER: &str = "AH_SNAPSHOT_PROVIDER";
/// `AH_BRANCH_EXEC_PATH` — where the provider created the working copy.
pub const ENV_BRANCH_EXEC_PATH: &str = "AH_BRANCH_EXEC_PATH";
/// `AH_BRANCH_PROVIDER` — the raw provider string, including `pending`/`none`.
pub const ENV_BRANCH_PROVIDER: &str = "AH_BRANCH_PROVIDER";
/// `AH_BRANCH_TASK_ID` — the git task branch checked out in the working copy.
pub const ENV_BRANCH_TASK_ID: &str = "AH_BRANCH_TASK_ID";
/// `AH_SNAPSHOT_CLEANUP_TOKEN` — an *outer* workspace's token, always cleared.
pub const ENV_SNAPSHOT_CLEANUP_TOKEN: &str = "AH_SNAPSHOT_CLEANUP_TOKEN";

/// The provider names `AH_SNAPSHOT_PROVIDER` may carry, per
/// `specs/Composable-Branch-Agent-Workflow.md`: "the provider that created this
/// branch (git, zfs, btrfs, agentharborfs)".
///
/// Anything else — `none`, `pending`, an unrecognized name — is **removed**
/// rather than exported. Exporting `none` would not mean "no provider recorded":
/// the snapshot hook maps it to `SnapshotProviderKind::Disable`
/// (`crate::agent::fs`), so it would silently switch checkpointing off for every
/// command run in the branch.
pub const SPEC_SNAPSHOT_PROVIDERS: &[&str] = &["git", "zfs", "btrfs", "agentharborfs"];

/// Everything a command running inside a branch is told about that branch.
#[derive(Debug, Clone, Copy)]
pub struct BranchContext<'a> {
    /// The branch id.
    pub branch_id: &'a str,
    /// Where the working copy is visible to the command. `None` before the
    /// working copy exists (the `pre-create` hook runs in the *source*).
    pub branch_path: Option<&'a Path>,
    /// Where the provider created the working copy. Equal to `branch_path`
    /// unless the view is bound over the source path.
    pub provider_exec_path: Option<&'a Path>,
    /// The provider name as the provider reported it.
    pub provider: &'a str,
    /// The git task branch checked out inside the working copy, if any.
    pub task_id: Option<&'a str>,
}

impl<'a> BranchContext<'a> {
    /// The context for a branch whose working copy is used at the path the
    /// provider created it at — no binding involved.
    pub fn at_provider_path(
        branch_id: &'a str,
        exec_path: &'a Path,
        provider: &'a str,
        task_id: Option<&'a str>,
    ) -> Self {
        Self {
            branch_id,
            branch_path: Some(exec_path),
            provider_exec_path: Some(exec_path),
            provider,
            task_id,
        }
    }

    /// The context for the `pre-create` hook: a branch id exists, a working copy
    /// does not yet.
    pub fn before_allocation(branch_id: &'a str, task_id: Option<&'a str>) -> Self {
        Self {
            branch_id,
            branch_path: None,
            provider_exec_path: None,
            provider: "pending",
            task_id,
        }
    }
}

/// The branch environment as a list of `(name, value)` pairs, where `None` means
/// **remove the variable**.
///
/// Removal is as important as setting: `ah branch exec` may be run from inside
/// another branch (or from a sandbox that exported a cleanup token), and a
/// leftover value from that outer context would describe the wrong workspace to
/// every tool that reads it. A pure function so the whole table is testable
/// without spawning anything.
pub fn branch_env(ctx: &BranchContext<'_>) -> Vec<(&'static str, Option<OsString>)> {
    let path_value = |p: Option<&Path>| p.map(|p| p.as_os_str().to_os_string());
    vec![
        (ENV_BRANCH_ID, Some(OsString::from(ctx.branch_id))),
        (ENV_BRANCH_PATH, path_value(ctx.branch_path)),
        (ENV_BRANCH_EXEC_PATH, path_value(ctx.provider_exec_path)),
        (
            ENV_SNAPSHOT_PROVIDER,
            SPEC_SNAPSHOT_PROVIDERS
                .contains(&ctx.provider)
                .then(|| OsString::from(ctx.provider)),
        ),
        (ENV_BRANCH_PROVIDER, Some(OsString::from(ctx.provider))),
        (ENV_BRANCH_TASK_ID, ctx.task_id.map(OsString::from)),
        // The token belongs to whichever workspace the *outer* launcher
        // prepared. Leaving it set would make a snapshot taken inside this
        // branch address that other workspace.
        (ENV_SNAPSHOT_CLEANUP_TOKEN, None),
    ]
}

/// Apply [`branch_env`] to a command that is about to be spawned.
pub fn apply_branch_env(command: &mut Command, ctx: &BranchContext<'_>) {
    for (key, value) in branch_env(ctx) {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
}

/// The branch working copy the current process is running inside, if any.
///
/// Prefers the spec name and falls back to the historical alias, so a process
/// launched by an older `ah` (or by a `[branch]` hook documented with the old
/// name) is still recognized. A relative or empty value is ignored: it cannot
/// name a workspace, and treating it as one is how a logical branch id once got
/// mistaken for a directory.
pub fn branch_path_from_env() -> Option<PathBuf> {
    [ENV_BRANCH_PATH, ENV_BRANCH_EXEC_PATH]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .find(|path| path.is_absolute())
}

/// Where the provider actually created the working copy of the branch this
/// process is inside, if any.
///
/// This is what a **snapshot** of the current branch must be taken against: in a
/// path-preserved view the visible path resolves to the *source* dataset in the
/// host mount table, so snapshotting the visible path would snapshot the
/// branch's parent.
pub fn branch_provider_path_from_env() -> Option<PathBuf> {
    [ENV_BRANCH_EXEC_PATH, ENV_BRANCH_PATH]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .find(|path| path.is_absolute())
}

/// The exit code a shell reports when it could not run the program at all.
///
/// `sh` uses **127** for "command not found" and **126** for "found but not
/// executable". Matching it means `ah branch exec b -- nosuchtool` is
/// indistinguishable from `sh -c nosuchtool`, so existing scripts that branch on
/// these codes keep working.
pub fn exit_code_for_spawn_error(error: &std::io::Error) -> i32 {
    match error.kind() {
        std::io::ErrorKind::NotFound => 127,
        _ => 126,
    }
}

/// The command `ah branch enter` runs when the user named none.
///
/// `specs/Composable-Branch-Agent-Workflow.md` says "run CMD or `$SHELL`". This
/// deliberately honors `$SHELL` even though `[branch]` *hooks* deliberately do
/// not: a hook is a script committed to a repository and shared between
/// developers, so it must not be interpreted by whichever login shell each of
/// them happens to use — while an interactive shell is precisely a personal
/// preference, and entering a branch is an interactive act.
pub fn default_interactive_shell() -> Vec<OsString> {
    #[cfg(unix)]
    {
        let shell = std::env::var_os("SHELL").filter(|value| !value.is_empty());
        vec![shell.unwrap_or_else(|| OsString::from("/bin/sh"))]
    }
    #[cfg(windows)]
    {
        let shell = std::env::var_os("ComSpec").filter(|value| !value.is_empty());
        vec![shell.unwrap_or_else(|| OsString::from("cmd.exe"))]
    }
}

/// How the branch's working copy is made available to the command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchView {
    /// Run in the directory the provider created. Used for worktree and
    /// in-place branches, where the working copy already is a real directory the
    /// command can simply enter.
    AtProviderPath(PathBuf),
    /// Run with the provider's working copy bound over the source repository
    /// path inside a private mount namespace, so the command sees the branch at
    /// the path the repository normally occupies.
    BoundOverSourcePath {
        /// The provider's working copy — the bind source.
        exec_path: PathBuf,
        /// The original repository path — the bind target and the cwd.
        source_path: PathBuf,
    },
}

impl BranchView {
    /// The path the command's cwd will be, and the value of `AH_BRANCH_PATH`.
    pub fn visible_path(&self) -> &Path {
        match self {
            BranchView::AtProviderPath(path) => path,
            BranchView::BoundOverSourcePath { source_path, .. } => source_path,
        }
    }

    /// The path the provider created, and the value of `AH_BRANCH_EXEC_PATH`.
    pub fn provider_path(&self) -> &Path {
        match self {
            BranchView::AtProviderPath(path) => path,
            BranchView::BoundOverSourcePath { exec_path, .. } => exec_path,
        }
    }
}

/// Decide how to present a branch's working copy, from what was recorded about
/// it.
///
/// A path-preserving view is built exactly when the working copy is somewhere
/// other than the source repository *and* the platform can build one. Everything
/// else runs at the provider's path, which is what every existing consumer
/// (`create --exec`, `ah agent start`, the task executor) already does.
///
/// Git worktrees deliberately stay at the provider's path even though the paths
/// differ: a worktree is a directory whose `.git` **file** points back into the
/// original repository, so binding it over that repository would replace the
/// very directory the pointer targets and break every git operation — the same
/// reason `crate::sandbox` excludes git from its bind.
pub fn plan_branch_view(exec_path: &Path, source_path: &Path, provider: &str) -> BranchView {
    let paths_differ = exec_path != source_path;
    let bindable = cfg!(target_os = "linux") && provider != "git" && source_path.is_dir();
    if paths_differ && bindable {
        BranchView::BoundOverSourcePath {
            exec_path: exec_path.to_path_buf(),
            source_path: source_path.to_path_buf(),
        }
    } else {
        BranchView::AtProviderPath(exec_path.to_path_buf())
    }
}

/// The path a **launcher** attaching to a branch must use as its working
/// directory.
///
/// One function rather than a method call at the attachment site, because the
/// decision is the whole of M8's first deliverable's last sentence ("The path
/// handed to `--cwd` is the branch's **provider** path") and the attachment
/// site is not reachable from a test: it loads the configuration, resolves the
/// branch through `prepare_branch_launch` and mutates this process's
/// environment. Mutating `view.provider_path()` to `view.visible_path()` there
/// killed nothing, because the only portable fixture creates a `worktree`
/// branch, for which [`BranchView::AtProviderPath`] makes the two accessors
/// return the same path — so the site was pinned by nothing and the e2e layer
/// cannot pin it without a ZFS or Btrfs `cow-overlay` branch bound over its
/// source.
///
/// The rule: a launcher takes the provider's path even when a path-preserving
/// presentation exists, because that presentation belongs to a process about
/// to be replaced by `exec`, and a launcher with a recorder, a sandbox and an
/// agent still to start cannot take it.
#[must_use]
pub fn launcher_working_directory(view: &BranchView) -> &Path {
    view.provider_path()
}

/// Exit the way `status` says the command ended.
///
/// A signal death is re-raised on ourselves rather than turned into an exit
/// code, so the caller's shell reports "Terminated"/"Killed" for a command run
/// through `ah branch exec` exactly as it would for the command run directly.
#[cfg(unix)]
fn exit_like(status: std::process::ExitStatus) -> ! {
    use std::os::unix::process::ExitStatusExt;

    if let Some(signal) = status.signal() {
        // Restore the default disposition first: re-raising a signal we are
        // ignoring or handling would not kill us, and we would then report a
        // success we did not have.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
    }
    std::process::exit(status.code().unwrap_or(1))
}

#[cfg(not(unix))]
fn exit_like(status: std::process::ExitStatus) -> ! {
    std::process::exit(status.code().unwrap_or(1))
}

/// Run `argv` inside the branch and never come back.
///
/// On success this process *becomes* the command (or exits with exactly its
/// status), which is what `ah branch exec`'s contract requires: stdio, the
/// controlling terminal and job control are the command's, its exit status is
/// reported unchanged, and Ctrl-C does not leave an orphan behind. An error is
/// returned only when the command could not be started.
pub async fn run_in_branch(
    ctx: &BranchContext<'_>,
    view: &BranchView,
    argv: &[OsString],
) -> Result<std::convert::Infallible> {
    anyhow::ensure!(!argv.is_empty(), "no command to run in the branch");

    // Export the branch context into *our* environment: the command inherits
    // it, and — for the bound view — so does the launcher machinery, which
    // spawns the command through a fork rather than through `Command::env`.
    for (key, value) in branch_env(ctx) {
        match value {
            // Safety: `ah` is about to exec or fork-and-exec; no other thread
            // reads the environment between here and then.
            Some(value) => unsafe { std::env::set_var(key, value) },
            None => unsafe { std::env::remove_var(key) },
        }
    }

    match view {
        BranchView::AtProviderPath(path) => exec_at_path(path, argv),
        BranchView::BoundOverSourcePath {
            exec_path,
            source_path,
        } => {
            let status = run_in_bound_view(ctx.branch_id, exec_path, source_path, argv).await?;
            exit_like(status)
        }
    }
}

/// Replace this process with `argv`, running in `path`.
fn exec_at_path(path: &Path, argv: &[OsString]) -> Result<std::convert::Infallible> {
    // chdir first, and fail loudly: with the cwd wrong, a relative `./tool`
    // would resolve outside the branch, and a missing working copy would be
    // misreported as "command not found".
    std::env::set_current_dir(path)
        .with_context(|| format!("cannot enter the branch working copy {}", path.display()))?;
    // Shells trust a valid `$PWD` over `getcwd()`, and a stale one inherited
    // from the caller would make the prompt and `pwd` disagree with reality.
    unsafe { std::env::set_var("PWD", path) };

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        // `exec` only returns on failure.
        let error = command.exec();
        Err(anyhow::Error::new(SpawnFailure {
            program: argv[0].clone(),
            code: exit_code_for_spawn_error(&error),
            source: error,
        }))
    }
    #[cfg(not(unix))]
    {
        let status = Command::new(&argv[0]).args(&argv[1..]).status().map_err(|error| {
            anyhow::Error::new(SpawnFailure {
                program: argv[0].clone(),
                code: exit_code_for_spawn_error(&error),
                source: error,
            })
        })?;
        exit_like(status)
    }
}

/// A command that could not be started, carrying the shell exit code the caller
/// must exit with so "not found" stays distinguishable from a command that ran
/// and failed.
#[derive(Debug)]
pub struct SpawnFailure {
    /// The program we tried to run.
    pub program: OsString,
    /// 127 (not found) or 126 (not executable).
    pub code: i32,
    /// The underlying OS error.
    pub source: std::io::Error,
}

impl std::fmt::Display for SpawnFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "cannot run '{}': {}",
            self.program.to_string_lossy(),
            self.source
        )
    }
}

impl std::error::Error for SpawnFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Run `argv` with `exec_path` bound over `source_path`, cwd `source_path`.
///
/// This calls the product's existing path-preservation machinery rather than
/// adding a second one: [`sandbox_core::AgentHarborFsOverlayConfig`] is the same
/// configuration `crate::sandbox` builds for a ZFS/Btrfs `cow-overlay`
/// workspace, and `sandbox-core` performs the `CLONE_NEWUSER|CLONE_NEWNS`
/// unshare, the recursive `MS_PRIVATE` on `/`, and the bind. The one difference
/// is the scope: a branch view is filesystem isolation only, so
/// [`MountNamespaceScope::PathPreservingViewOnly`] stops before the sandbox's
/// process-isolation mounts (`/proc`, a private `/tmp`, tmpfs masks over the
/// user's credential directories, hidden devices). Process isolation remains the
/// separate `ah agent sandbox` layer that stacks on top of this one.
#[cfg(target_os = "linux")]
async fn run_in_bound_view(
    branch_id: &str,
    exec_path: &Path,
    source_path: &Path,
    argv: &[OsString],
) -> Result<std::process::ExitStatus> {
    use sandbox_core::namespaces::NamespaceConfig;
    use sandbox_core::{AgentHarborFsOverlayConfig, MountNamespaceScope, ProcessConfig, Sandbox};

    // `sandbox-core` speaks `String`, so a non-UTF-8 argument cannot cross into
    // it. Say so instead of mangling the command.
    let command = argv
        .iter()
        .map(|arg| {
            arg.to_str().map(str::to_string).ok_or_else(|| {
                anyhow::anyhow!(
                    "cannot run a command with non-UTF-8 arguments in a path-preserving \
                     branch view: {:?}",
                    arg
                )
            })
        })
        .collect::<Result<Vec<String>>>()?;

    // Single-UID identity mapping, the same choice `crate::sandbox` makes and for
    // the same reasons: the command *is* the caller throughout, so mount, chdir
    // and every file it creates hit exactly the permissions the caller already
    // has — a repository under a mode-0700 `$HOME` stays traversable, and files
    // written in the branch are owned by the user rather than by a subordinate
    // uid. `getuid()` also keeps returning the real uid, which programs that
    // refuse to run as root depend on. User-namespace *owner* semantics grant
    // CAP_SYS_ADMIN inside the namespace regardless of the mapped uid, so the
    // bind mount still works.
    let real_uid = nix::unistd::Uid::current().as_raw();
    let real_gid = nix::unistd::Gid::current().as_raw();
    let namespace_config = NamespaceConfig {
        // The two namespaces path preservation needs, and only those: the user
        // namespace is what lets an unprivileged `ah` mount at all, and the
        // mount namespace is what confines the bind to this command's subtree
        // so the host keeps seeing the original repository.
        user_ns: true,
        mount_ns: true,
        pid_ns: false,
        uts_ns: false,
        ipc_ns: false,
        net_ns: false,
        time_ns: false,
        uid_map: Some(format!("{real_uid} {real_uid} 1")),
        gid_map: Some(format!("{real_gid} {real_gid} 1")),
    };

    let process_config = ProcessConfig {
        command,
        working_dir: Some(source_path.to_string_lossy().to_string()),
        // Inherited, not replaced: the branch context was exported into this
        // process before we got here, and `ah branch exec` is a launcher, not a
        // sandbox — stripping the caller's environment would break the very
        // commands the spec shows being stacked on it.
        env: Vec::new(),
        tmpfs_size: None,
        net_isolation: false,
        allow_internet: true,
        agentharborfs_overlay: Some(AgentHarborFsOverlayConfig {
            fuse_mount_path: exec_path.to_string_lossy().to_string(),
            branch_view_path: exec_path.to_string_lossy().to_string(),
            branch_id: Some(branch_id.to_string()),
        }),
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: true,
        init_files: Vec::new(),
        egress_allowlist_ips: Vec::new(),
        egress_allowlist_hosts: Vec::new(),
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let mut sandbox = Sandbox::with_namespace_config(namespace_config)
        .with_process_config(process_config)
        .with_mount_namespace_scope(MountNamespaceScope::PathPreservingViewOnly);

    sandbox.exec_process_status().await.map_err(|error| {
        anyhow::anyhow!(
            "failed to run the command with the branch working copy {} bound over {}: {error}",
            exec_path.display(),
            source_path.display()
        )
    })
}

#[cfg(not(target_os = "linux"))]
async fn run_in_bound_view(
    _branch_id: &str,
    exec_path: &Path,
    source_path: &Path,
    _argv: &[OsString],
) -> Result<std::process::ExitStatus> {
    // [`plan_branch_view`] never asks for a bound view off Linux, so reaching
    // here is a programming error rather than a user-facing limitation.
    anyhow::bail!(
        "path-preserving branch views need Linux mount namespaces; \
         cannot bind {} over {} on this platform",
        exec_path.display(),
        source_path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of<'a>(
        entries: &'a [(&'static str, Option<OsString>)],
        key: &str,
    ) -> Option<&'a OsString> {
        entries
            .iter()
            .find(|(name, _)| *name == key)
            .and_then(|(_, value)| value.as_ref())
    }

    fn is_removed(entries: &[(&'static str, Option<OsString>)], key: &str) -> bool {
        entries.iter().any(|(name, value)| *name == key && value.is_none())
    }

    /// The spec names and the historical aliases are both exported, so a reader
    /// written against either spelling sees the branch. For an unbound branch
    /// the two path spellings carry the same value, which is what keeps every
    /// pre-existing `AH_BRANCH_EXEC_PATH` reader correct.
    #[test]
    fn branch_exec_env_exports_spec_names_and_legacy_aliases() {
        let exec = Path::new("/tmp/ah-zfs-clones/clone/repo");
        let ctx = BranchContext::at_provider_path("branch-1", exec, "zfs", Some("task-42"));
        let env = branch_env(&ctx);

        assert_eq!(env_of(&env, ENV_BRANCH_ID).unwrap(), "branch-1");
        assert_eq!(env_of(&env, ENV_BRANCH_PATH).unwrap(), exec.as_os_str());
        assert_eq!(
            env_of(&env, ENV_BRANCH_EXEC_PATH).unwrap(),
            exec.as_os_str()
        );
        assert_eq!(env_of(&env, ENV_SNAPSHOT_PROVIDER).unwrap(), "zfs");
        assert_eq!(env_of(&env, ENV_BRANCH_PROVIDER).unwrap(), "zfs");
        assert_eq!(env_of(&env, ENV_BRANCH_TASK_ID).unwrap(), "task-42");
        // An outer sandbox's token must never describe this branch.
        assert!(is_removed(&env, ENV_SNAPSHOT_CLEANUP_TOKEN));
    }

    /// In a path-preserved view the two path variables are different facts: the
    /// visible path is the original repository path, the provider path is the
    /// clone. A snapshot resolves the provider path, so conflating them would
    /// snapshot the branch's parent dataset.
    #[test]
    fn branch_exec_env_separates_visible_and_provider_paths_in_a_bound_view() {
        let exec = Path::new("/tmp/ah-zfs-clones/clone/repo");
        let source = Path::new("/srv/repo");
        let ctx = BranchContext {
            branch_id: "branch-1",
            branch_path: Some(source),
            provider_exec_path: Some(exec),
            provider: "zfs",
            task_id: None,
        };
        let env = branch_env(&ctx);
        assert_eq!(env_of(&env, ENV_BRANCH_PATH).unwrap(), source.as_os_str());
        assert_eq!(
            env_of(&env, ENV_BRANCH_EXEC_PATH).unwrap(),
            exec.as_os_str()
        );
        assert!(is_removed(&env, ENV_BRANCH_TASK_ID));
    }

    /// A launcher attaching to a branch takes the **provider** path, even when
    /// a path-preserving presentation exists.
    ///
    /// M8's first deliverable ends on this sentence, and until this cell it was
    /// the one part of it nothing asserted: `attach_to_branch` is reached only
    /// after a configuration load, a branch resolution and an environment
    /// mutation, and the only portable fixture creates a `worktree` branch —
    /// for which [`BranchView::AtProviderPath`] makes `visible_path` and
    /// `provider_path` the same path, so swapping them end to end is
    /// observationally identical. Measured: mutating the attachment site to
    /// `visible_path` killed nothing across the launcher e2e suites and the
    /// `ah-cli` unit suite.
    ///
    /// Two rows, because one of them is the whole point: the bound view is the
    /// shape where the two paths differ, and the launcher must still get the
    /// provider's.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    fn test_a_launcher_attaching_to_a_branch_runs_at_the_provider_path() {
        // The portable shape: one path, so this row says only that nothing
        // invented a second one.
        let at_provider = BranchView::AtProviderPath(PathBuf::from("/w/worktrees/branch-1"));
        assert_eq!(
            launcher_working_directory(&at_provider),
            Path::new("/w/worktrees/branch-1")
        );

        // The shape that distinguishes them. A `cow-overlay` branch can be
        // *presented* at the repository's own path inside a mount namespace,
        // and a launcher cannot take that presentation: it has a recorder, a
        // sandbox and an agent still to start, and the namespace belongs to a
        // process about to be replaced by `exec`.
        let bound = BranchView::BoundOverSourcePath {
            exec_path: PathBuf::from("/tmp/ah-zfs-clones/clone/repo"),
            source_path: PathBuf::from("/srv/repo"),
        };
        assert_eq!(
            launcher_working_directory(&bound),
            Path::new("/tmp/ah-zfs-clones/clone/repo"),
            "a launcher runs where the working copy really is, not where it is presented"
        );
        assert_ne!(
            launcher_working_directory(&bound),
            bound.visible_path(),
            "…and the two are genuinely different facts in this shape, so the row is not \
             vacuous the way the worktree row alone would be"
        );
    }

    /// `none` is not a provider name the spec lists, and exporting it would
    /// switch snapshotting *off* rather than say "unknown". It is removed, as is
    /// any other unrecognized value.
    #[test]
    fn branch_exec_env_clears_snapshot_provider_for_non_spec_providers() {
        for provider in ["none", "disable", "pending", "weird"] {
            let ctx = BranchContext::at_provider_path("branch-1", Path::new("/w"), provider, None);
            let env = branch_env(&ctx);
            assert!(
                is_removed(&env, ENV_SNAPSHOT_PROVIDER),
                "{provider} must not be exported as AH_SNAPSHOT_PROVIDER"
            );
            // The raw alias still reports it, which is what the hook
            // documentation promises.
            assert_eq!(env_of(&env, ENV_BRANCH_PROVIDER).unwrap(), provider);
        }
    }

    /// The `pre-create` hook runs before the working copy exists, so both path
    /// variables are *removed* — an inherited path from an outer branch would
    /// otherwise point the hook at the wrong workspace.
    #[test]
    fn branch_exec_env_pre_create_has_no_path() {
        let ctx = BranchContext::before_allocation("branch-1", None);
        let env = branch_env(&ctx);
        assert!(is_removed(&env, ENV_BRANCH_PATH));
        assert!(is_removed(&env, ENV_BRANCH_EXEC_PATH));
        assert!(is_removed(&env, ENV_SNAPSHOT_PROVIDER));
        assert_eq!(env_of(&env, ENV_BRANCH_PROVIDER).unwrap(), "pending");
    }

    /// Shell conventions, so `ah branch exec` and `sh -c` agree.
    #[test]
    fn branch_exec_spawn_errors_map_to_shell_codes() {
        use std::io::{Error, ErrorKind};
        assert_eq!(
            exit_code_for_spawn_error(&Error::new(ErrorKind::NotFound, "x")),
            127
        );
        assert_eq!(
            exit_code_for_spawn_error(&Error::new(ErrorKind::PermissionDenied, "x")),
            126
        );
        assert_eq!(
            exit_code_for_spawn_error(&Error::new(ErrorKind::IsADirectory, "x")),
            126
        );
    }

    /// A cow-overlay branch whose working copy is elsewhere gets a bound view on
    /// Linux; a worktree never does, because a worktree's `.git` file points back
    /// into the very repository the bind would cover.
    #[test]
    fn branch_exec_plans_a_bound_view_only_where_it_is_correct() {
        let source = tempfile::TempDir::new().expect("temp source repo");
        let source_path = source.path();
        let clone = Path::new("/tmp/ah-zfs-clones/clone/repo");

        let zfs = plan_branch_view(clone, source_path, "zfs");
        if cfg!(target_os = "linux") {
            assert_eq!(
                zfs,
                BranchView::BoundOverSourcePath {
                    exec_path: clone.to_path_buf(),
                    source_path: source_path.to_path_buf(),
                }
            );
            assert_eq!(zfs.visible_path(), source_path);
            assert_eq!(zfs.provider_path(), clone);
        } else {
            assert_eq!(zfs, BranchView::AtProviderPath(clone.to_path_buf()));
        }

        // Git worktrees run where git made them.
        assert_eq!(
            plan_branch_view(clone, source_path, "git"),
            BranchView::AtProviderPath(clone.to_path_buf())
        );
        // An in-place branch has nothing to bind.
        assert_eq!(
            plan_branch_view(source_path, source_path, "zfs"),
            BranchView::AtProviderPath(source_path.to_path_buf())
        );
        // A source directory that no longer exists cannot be a bind target;
        // running at the provider's path still works.
        assert_eq!(
            plan_branch_view(clone, Path::new("/no/such/source"), "zfs"),
            BranchView::AtProviderPath(clone.to_path_buf())
        );
    }
}
