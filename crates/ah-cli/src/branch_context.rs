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
//! That machinery already exists and is what `ah sandbox` uses
//! ([`sandbox_core::AgentHarborFsOverlayConfig`], applied by
//! `sandbox-core`'s `mount_agentharborfs_overlay`, configured for ZFS/Btrfs in
//! `crate::sandbox`). This module calls it, in its
//! [`MountNamespaceScope::PathPreservingViewOnly`] mode — the branch is
//! *filesystem* isolation, and process isolation stays the separate, composable
//! `ah sandbox` layer the same spec describes under "Stacking".
//!
//! ## `AH_BRANCH_PATH` vs `AH_BRANCH_EXEC_PATH`
//!
//! Inside a path-preserved view these two are genuinely different facts, and
//! consumers need both:
//!
//! - `AH_BRANCH_PATH` (the spec name) is where the branch's working copy is
//!   **visible** — the original workspace root. The command may run below it;
//!   nested sandboxes use this root as their writable boundary.
//! - `AH_BRANCH_EXEC_PATH` (historically the only name) keeps its literal
//!   meaning: where the **provider** created the working copy. A snapshot taken
//!   from inside the view must resolve *that* path, or it would resolve the
//!   source dataset through the host mount table and snapshot the branch's
//!   parent instead of the branch.
//!
//! They are equal for every branch that is not bound over its source (worktree,
//! in-place, and any host where a path-preserving view cannot be built), which
//! is why the historical single-value readers keep working.
//!
//! ## What is bound: the dataset, not the directory
//!
//! A ZFS clone is a copy of a whole **dataset**, so the view binds the clone's
//! root over the source dataset's mount point and starts the command at the
//! repository path inside it ([`plan_view_binding`]). Binding only the
//! repository directory left everything beside it — sibling repositories, a
//! `.repo` directory a `.git` link points into, `~/.cache` with its warm build
//! outputs — as the live host copies, and under a sandbox's private `/tmp`
//! made them disappear outright. What the clone does not contain, and what the
//! host must keep seeing written, is carried across the bind instead: mounts
//! below the dataset root, and the launcher's own state ([`launcher_live_paths`]).
//!
//! ## Launchers enter the view too
//!
//! `ah <agent> --branch`, and an agent launch whose freshly prepared workspace
//! is a clone, run the **launcher itself** inside the view
//! ([`reexec_in_bound_view`]) — the composition the spec already documents as
//! `ah branch exec <BRANCH> -- ah <agent>`. Everything the launcher starts (the
//! sandbox, an unsandboxed agent, an ACP adapter) inherits the view, so no
//! launch arm can run the agent at the clone's own path.
//!
//! ## Being inside a branch is a fact about the mount table, not the environment
//!
//! The branch context variables are inherited by every descendant, including
//! ones that end up outside the view (a process the daemon starts on the
//! host). A nested launcher therefore checks that the path `AH_BRANCH_PATH`
//! names really *is* the branch's working copy ([`view_presence`]) before
//! trusting it, rebuilds the view when it is not, and refuses when it cannot
//! tell — it never runs on the source tree believing it is in the branch.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

#[cfg(target_os = "linux")]
mod leftovers;

#[cfg(target_os = "linux")]
pub use leftovers::TerminationHold;

/// See the Linux definition; elsewhere there is no branch view to tear down.
#[cfg(not(target_os = "linux"))]
pub struct TerminationHold;

/// Hold this process's termination signals from now until it exits, so that a
/// second `SIGTERM` or Ctrl-C cannot kill an agent launcher halfway through
/// tearing down its branch view ([`reexec_in_bound_view`]). The caller keeps
/// the hold alive until [`exit_like`].
pub fn hold_termination_signals() -> TerminationHold {
    #[cfg(target_os = "linux")]
    {
        TerminationHold::install()
    }
    #[cfg(not(target_os = "linux"))]
    {
        TerminationHold
    }
}

/// `AH_BRANCH_ID` — the provider-agnostic branch id (spec).
pub const ENV_BRANCH_ID: &str = "AH_BRANCH_ID";
/// `AH_BRANCH_PATH` — where the branch working copy is visible (spec).
pub const ENV_BRANCH_PATH: &str = "AH_BRANCH_PATH";
/// `AH_SNAPSHOT_PROVIDER` — the provider that created the branch (spec).
pub const ENV_SNAPSHOT_PROVIDER: &str = "AH_SNAPSHOT_PROVIDER";
/// `AH_BRANCH_EXEC_PATH` — where the provider created the working copy.
pub const ENV_BRANCH_EXEC_PATH: &str = "AH_BRANCH_EXEC_PATH";
/// `AH_BRANCH_EXEC_INODE` — `<st_dev>:<st_ino>` of the provider's working copy,
/// as the launcher that exported the context saw it. What lets a nested launch
/// verify a branch presented at its provider path, where there is no second
/// path to compare with (see [`claim_presence`]).
pub const ENV_BRANCH_EXEC_INODE: &str = "AH_BRANCH_EXEC_INODE";
/// `AH_BRANCH_PROVIDER` — the raw provider string, including `pending`/`none`.
pub const ENV_BRANCH_PROVIDER: &str = "AH_BRANCH_PROVIDER";
/// `AH_BRANCH_TASK_ID` — the git task branch checked out in the working copy.
pub const ENV_BRANCH_TASK_ID: &str = "AH_BRANCH_TASK_ID";
/// `AH_SNAPSHOT_CLEANUP_TOKEN` — an *outer* workspace's token, always cleared.
pub const ENV_SNAPSHOT_CLEANUP_TOKEN: &str = "AH_SNAPSHOT_CLEANUP_TOKEN";
/// `AH_BRANCH_BINDING` — how the branch is entered when a directory is not
/// enough: `interpose` for an AgentHarborFS interpose branch, whose bound
/// processes carry the shim, the daemon endpoint
/// (`AGENTHARBORFS_INTERPOSE_SOCKET`) and the daemon branch id
/// (`AGENTHARBORFS_BRANCH_ID`). Unset for every other branch.
pub const ENV_BRANCH_BINDING: &str = "AH_BRANCH_BINDING";
/// The [`ENV_BRANCH_BINDING`] value of an interpose branch.
pub const BINDING_INTERPOSE: &str = ah_local_db::branch_workspaces::BINDING_INTERPOSE;
/// The interpose shim's daemon endpoint variable.
pub const ENV_INTERPOSE_SOCKET: &str = "AGENTHARBORFS_INTERPOSE_SOCKET";
/// The interpose shim's branch variable: the daemon's branch id it binds to.
pub const ENV_INTERPOSE_BRANCH_ID: &str = "AGENTHARBORFS_BRANCH_ID";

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
            ENV_BRANCH_EXEC_INODE,
            ctx.provider_exec_path.and_then(directory_identity).map(OsString::from),
        ),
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
        // Set again by the interpose launcher for an interpose branch
        // ([`run_in_branch`]); an outer interpose binding must not describe
        // this one.
        (ENV_BRANCH_BINDING, None),
    ]
}

/// `<st_dev>:<st_ino>` of the directory at `path`, the value of
/// [`ENV_BRANCH_EXEC_INODE`]. `None` when it cannot be read — then nothing is
/// exported, and a nested launch that needs the fingerprint refuses.
pub fn directory_identity(path: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path).ok()?;
        meta.is_dir().then(|| format!("{}:{}", meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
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

/// Apply [`branch_env`] to **this process**, so everything it starts inherits
/// the branch context.
///
/// Only for a launcher about to start its children (or re-run itself) — before
/// it has spawned threads that read the environment.
pub fn export_branch_env(ctx: &BranchContext<'_>) {
    for (key, value) in branch_env(ctx) {
        match value {
            // Safety: called by a launcher before it spawns the children that
            // are meant to inherit the context, and before any thread of its
            // own reads the environment.
            Some(value) => unsafe { std::env::set_var(key, value) },
            None => unsafe { std::env::remove_var(key) },
        }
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
        /// The original workspace path — the bind target.
        source_path: PathBuf,
    },
    /// Run bound to an AgentHarborFS interpose branch, at the source path,
    /// where only bound processes see the branch (`specs/CLI/snapshot.md`
    /// § `ah branch exec`, "Branches isolated by process interposition").
    Interposed(InterposeView),
}

/// An AgentHarborFS interpose branch as a process enters it: bound through
/// the interpose shim to a branch the daemon at `endpoint` serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterposeView {
    /// The source path, where bound processes see the branch; the value of
    /// `AH_BRANCH_PATH` (the branch is path-preserving by construction).
    pub source_path: PathBuf,
    /// Where the daemon keeps the branch's upper layer, as the provider
    /// reported it; the value of `AH_BRANCH_EXEC_PATH`. No process uses it
    /// as a working directory. Equal to `source_path` when the provider
    /// reported no separate upper (a branch made inside a bound process).
    pub upper_path: PathBuf,
    /// The daemon endpoint (`AGENTHARBORFS_INTERPOSE_SOCKET`).
    pub endpoint: PathBuf,
    /// The daemon's id of the branch (`AGENTHARBORFS_BRANCH_ID`).
    pub daemon_branch_id: String,
}

impl BranchView {
    /// The visible root of the view, and the value of `AH_BRANCH_PATH`.
    pub fn visible_path(&self) -> &Path {
        match self {
            BranchView::AtProviderPath(path) => path,
            BranchView::BoundOverSourcePath { source_path, .. } => source_path,
            BranchView::Interposed(view) => &view.source_path,
        }
    }

    /// Map the recorded provider cwd into this root view without narrowing the
    /// branch identity inherited by nested sandboxes.
    pub fn working_directory(&self, exec_cwd: &Path) -> Result<PathBuf> {
        let relative = exec_cwd.strip_prefix(self.provider_path()).with_context(|| {
            format!(
                "branch launch cwd {} is outside workspace view {}",
                exec_cwd.display(),
                self.provider_path().display()
            )
        })?;
        if relative.as_os_str().is_empty() {
            Ok(self.visible_path().to_path_buf())
        } else {
            Ok(self.visible_path().join(relative))
        }
    }

    /// The path the provider created, and the value of `AH_BRANCH_EXEC_PATH`.
    pub fn provider_path(&self) -> &Path {
        match self {
            BranchView::AtProviderPath(path) => path,
            BranchView::BoundOverSourcePath { exec_path, .. } => exec_path,
            BranchView::Interposed(view) => &view.upper_path,
        }
    }
}

/// Decide how to present a branch's working copy, from what was recorded about
/// it.
///
/// A path-preserving view is built exactly when the working copy is somewhere
/// other than the source repository *and* the platform can build one. Everything
/// else runs at the provider's path. `ah branch exec`/`enter` and the agent
/// launchers (`--branch`, and a launch whose own workspace is a ZFS/Btrfs clone)
/// all take this plan; *what* a bound view binds is [`plan_view_binding`]'s
/// business.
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

/// The root view of a native snapshot prepared from a workspace, when the
/// provider's returned path has already been mapped to the launch cwd.
/// Branch identity must describe the creation root, not that cwd: nested
/// sandboxes use the branch identity as their writable boundary.
pub fn plan_workspace_branch_view(
    exec_cwd: &Path,
    source_cwd: &Path,
    provider: &str,
) -> Result<BranchView> {
    plan_recorded_workspace_branch_view(exec_cwd, source_cwd, provider, None)
}

/// Plan a saved branch without consulting live workspace markers. Legacy rows
/// can still be recovered at the provider path if their source has disappeared.
pub fn plan_recorded_workspace_branch_view(
    exec_cwd: &Path,
    source_cwd: &Path,
    provider: &str,
    recorded_root: Option<&Path>,
) -> Result<BranchView> {
    // WorkspacePrepare expands only native Linux snapshots to the workspace.
    // Other providers still return a view prepared at the launch directory.
    if !cfg!(target_os = "linux") || !matches!(provider, "zfs" | "btrfs") {
        return Ok(plan_branch_view(exec_cwd, source_cwd, provider));
    }
    let (source_cwd, source_root) = match recorded_root {
        Some(root) => (source_cwd.to_path_buf(), root.to_path_buf()),
        None => match source_cwd.canonicalize() {
            Ok(cwd) => {
                let root = ah_core::repository_isolation::workspace_root(&cwd)
                    .with_context(|| format!("resolve workspace root for {}", cwd.display()))?;
                (cwd, root)
            }
            Err(error) => {
                tracing::warn!(
                    "Cannot resolve legacy branch source {}: {}; using clone {}",
                    source_cwd.display(),
                    error,
                    exec_cwd.display()
                );
                return Ok(BranchView::AtProviderPath(exec_cwd.to_path_buf()));
            }
        },
    };
    let relative = source_cwd.strip_prefix(&source_root).with_context(|| {
        format!(
            "branch source {} is outside recorded workspace {}",
            source_cwd.display(),
            source_root.display()
        )
    })?;
    let exec_root = exec_cwd.ancestors().nth(relative.components().count()).with_context(|| {
        format!(
            "snapshot {} does not contain launch cwd {} below workspace {}",
            exec_cwd.display(),
            source_cwd.display(),
            source_root.display()
        )
    })?;
    anyhow::ensure!(
        exec_root.join(relative) == exec_cwd,
        "snapshot launch cwd {} does not match source {} below workspace {}",
        exec_cwd.display(),
        source_cwd.display(),
        source_root.display()
    );
    Ok(plan_branch_view(exec_root, &source_root, provider))
}

/// One row of `/proc/self/mountinfo`, reduced to what view planning needs.
///
/// Format: <https://man7.org/linux/man-pages/man5/proc_pid_mountinfo.5.html>.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountEntry {
    /// Where the mount is attached (field 5).
    pub mount_point: PathBuf,
    /// Which directory *of its filesystem* is mounted there (field 4): `/` for
    /// a whole filesystem or ZFS dataset, a subdirectory for a bind of one.
    pub root: PathBuf,
    /// The filesystem type (first field after the ` - ` separator).
    pub fs_type: String,
    /// The mount source: a ZFS dataset name, a block device, `tmpfs`, ….
    pub source: String,
}

/// Undo mountinfo's octal escaping of space, tab, newline and backslash,
/// returning the **bytes** the kernel escaped.
///
/// Bytes, not a string: a Linux path is any byte sequence, and a mount point
/// that is not UTF-8 must stay that exact path. Decoding it lossily turned it
/// into a path with U+FFFD in it — a path that does not exist, which the
/// sandbox then skipped as "nothing to carry", silently covering that mount
/// with the bind (a host filesystem vanished, or a tmpfs mask lifted and
/// exposed what it hid).
fn unescape_mountinfo(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        if field[i] == b'\\' && i + 3 < field.len() {
            let digits = &field[i + 1..i + 4];
            if digits.iter().all(|d| (b'0'..=b'7').contains(d)) {
                let value = digits.iter().fold(0u32, |acc, d| acc * 8 + u32::from(d - b'0'));
                if let Ok(byte) = u8::try_from(value) {
                    out.push(byte);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(field[i]);
        i += 1;
    }
    out
}

/// A mountinfo path field, exactly as the kernel names the path.
fn mountinfo_path(field: &[u8]) -> PathBuf {
    let bytes = unescape_mountinfo(field);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(OsString::from_vec(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// A mountinfo text field (filesystem type, source). Only ever displayed or
/// compared, so a lossy decoding is harmless.
fn mountinfo_text(field: &[u8]) -> String {
    String::from_utf8_lossy(&unescape_mountinfo(field)).into_owned()
}

/// Parse `/proc/self/mountinfo` text. Lines that do not have the documented
/// shape are skipped rather than failing the whole table.
pub fn parse_mountinfo(text: &str) -> Vec<MountEntry> {
    parse_mountinfo_bytes(text.as_bytes())
}

/// [`parse_mountinfo`] on the raw bytes of the file. The kernel escapes only
/// space, tab, newline and backslash, so any other byte of a path — a
/// non-UTF-8 one included — arrives raw; the fields are split on the ASCII
/// separators and each one is decoded on its own, so no path is ever
/// re-encoded.
pub fn parse_mountinfo_bytes(text: &[u8]) -> Vec<MountEntry> {
    text.split(|b| *b == b'\n')
        .filter_map(|line| {
            let fields: Vec<&[u8]> = line.split(|b| *b == b' ').collect();
            // The optional fields end at a lone `-`.
            let separator = fields.iter().position(|field| *field == b"-")?;
            let fs_type = fields.get(separator + 1)?;
            let source = fields.get(separator + 2)?;
            Some(MountEntry {
                root: mountinfo_path(fields[..separator].get(3)?),
                mount_point: mountinfo_path(fields[..separator].get(4)?),
                fs_type: mountinfo_text(fs_type),
                source: mountinfo_text(source),
            })
        })
        .collect()
}

/// This process's mount table.
pub fn read_mount_table() -> Result<Vec<MountEntry>> {
    let text = std::fs::read("/proc/self/mountinfo")
        .context("cannot read /proc/self/mountinfo to plan the branch view")?;
    Ok(parse_mountinfo_bytes(&text))
}

/// The mount `path` resolves through: the deepest mount point that is a prefix
/// of it, and among mounts stacked on one point the last (topmost) one.
fn mount_containing<'a>(mounts: &'a [MountEntry], path: &Path) -> Option<&'a MountEntry> {
    let mut best: Option<&MountEntry> = None;
    for entry in mounts {
        if !path.starts_with(&entry.mount_point) {
            continue;
        }
        let deeper = best.is_none_or(|b| {
            entry.mount_point.components().count() >= b.mount_point.components().count()
        });
        if deeper {
            best = Some(entry);
        }
    }
    best
}

/// Exactly what a path-preserving view mounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewBinding {
    /// The provider's copy that is bound: the clone's mount point when the whole
    /// dataset is bound, otherwise the working copy itself.
    pub bind_source: PathBuf,
    /// Where it is bound: the source dataset's mount point, or the repository.
    pub bind_target: PathBuf,
    /// The command's working directory — the repository path, inside the target.
    pub working_dir: PathBuf,
    /// Host paths below the target that keep their host content (see
    /// `sandbox_core::AgentHarborFsOverlayConfig::carried_host_paths`).
    pub carried_host_paths: Vec<PathBuf>,
}

/// Plan the bind that presents `exec_path` (the provider's working copy) at
/// `source_path` (the repository path).
///
/// **The whole dataset when the copy is a dataset clone.** The provider made
/// `exec_path` as `<clone mount point>/<rel>` from `<dataset mount point>/<rel>`
/// (`ZfsProvider` keeps the dataset-relative path). When the mount table shows
/// exactly that shape — the copy sits at `rel` below the root of a mount, the
/// repository sits at the same `rel` below the root of a mount of the same
/// filesystem type — the clone's root is bound over the dataset's mount point,
/// so siblings, a `.repo` that `.git` points into, and the caches in the same
/// dataset are all the branch's copies at their usual paths. Anything else
/// (a Btrfs snapshot subvolume, which is the repository and nothing more; a
/// dataset mounted at `/`, which cannot be bound over in place) keeps the
/// narrow bind of the working copy over the repository.
///
/// **What the clone does not contain is carried, or refused.** Mounts below the
/// target (a loop-mounted filesystem under `~/.cache`, a ZFS *child* dataset —
/// a clone never includes its children — or a sandbox's tmpfs masks) are
/// carried over the bind with their host content, as are the `live_paths` the
/// host must keep seeing written. A mount *inside the repository* is refused:
/// carrying it would send the command's writes there to the host, and leaving
/// it out would present an empty directory where the user has data.
///
/// **A sandbox's writable paths persist to the host.** `host_rw_paths` are a
/// sandbox's `--mount-rw`/`rw-paths`, which
/// `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1 lists as persisting
/// to the host. The sandbox bind-mounts each one onto itself *before* the
/// view's bind, so a bind over a whole dataset would cover them and send their
/// writes into the clone. One that lies beside the repository is therefore
/// carried like a live path. One that *contains* the repository (`--mount-rw
/// ~`) cannot be carried — that would carry the repository back to the host —
/// so the view keeps the narrow bind instead: the repository is the branch's,
/// everything else under that path stays the host's, exactly what the user
/// asked for. One inside the repository is part of the working copy and
/// belongs to the branch, as it always has.
pub fn plan_view_binding(
    exec_path: &Path,
    source_path: &Path,
    mounts: &[MountEntry],
    live_paths: &[PathBuf],
    host_rw_paths: &[PathBuf],
) -> Result<ViewBinding> {
    let working_dir = source_path.to_path_buf();
    let narrow = (exec_path.to_path_buf(), source_path.to_path_buf());
    let (bind_source, bind_target) = match dataset_roots(exec_path, source_path, mounts) {
        Some(_)
            if host_rw_paths.iter().any(|rw| working_dir.starts_with(rw) && rw != &working_dir) =>
        {
            narrow
        }
        Some(wide) => wide,
        None => narrow,
    };

    let mut carried: Vec<PathBuf> = Vec::new();
    for entry in mounts {
        let point = &entry.mount_point;
        if !point.starts_with(&bind_target) || point == &bind_target {
            continue;
        }
        if point.starts_with(&working_dir) {
            anyhow::bail!(
                "cannot present the branch at {}: {} is a separate {} mount ({}) inside the \
                 repository, and the branch's copy does not contain it — a ZFS clone never \
                 includes child datasets. Move that data out of the repository, or create the \
                 branch with `--working-copy worktree`",
                working_dir.display(),
                point.display(),
                entry.fs_type,
                entry.source
            );
        }
        carried.push(point.clone());
    }
    for path in live_paths.iter().chain(host_rw_paths) {
        // Only what the bind covers needs carrying, and nothing that is part of
        // the repository (or contains it) may be: the repository is exactly what
        // the branch replaces.
        if path.starts_with(&bind_target)
            && path != &bind_target
            && !path.starts_with(&working_dir)
            && !working_dir.starts_with(path)
        {
            carried.push(path.clone());
        }
    }
    carried.sort();
    carried.dedup();
    // A carried path below another carried path comes along with it (the
    // clone is recursive), so only the outermost ones are listed.
    let mut outermost: Vec<PathBuf> = Vec::new();
    for path in carried {
        if !outermost.iter().any(|kept| path.starts_with(kept)) {
            outermost.push(path);
        }
    }

    Ok(ViewBinding {
        bind_source,
        bind_target,
        working_dir,
        carried_host_paths: outermost,
    })
}

/// `(clone mount point, dataset mount point)` when `exec_path` is a dataset
/// clone of the dataset `source_path` lives in, per the mount table.
fn dataset_roots(
    exec_path: &Path,
    source_path: &Path,
    mounts: &[MountEntry],
) -> Option<(PathBuf, PathBuf)> {
    let clone = mount_containing(mounts, exec_path)?;
    let source = mount_containing(mounts, source_path)?;
    let whole = Path::new("/");
    // Both sides must be whole filesystems: a bind of a subtree (what a sandbox
    // shows when it carries only its working directory) does not expose the
    // dataset root, so there is nothing wider to bind.
    if clone.root != whole || source.root != whole || clone.fs_type != source.fs_type {
        return None;
    }
    // A dataset mounted at `/` cannot be bound over in place, and a copy that
    // shares the source's mount is not a separate dataset at all.
    if clone.mount_point == whole
        || source.mount_point == whole
        || clone.mount_point == source.mount_point
    {
        return None;
    }
    let rel = exec_path.strip_prefix(&clone.mount_point).ok()?;
    let source_root = source_path.strip_prefix(&source.mount_point).ok()?;
    (source_root == rel).then(|| (clone.mount_point.clone(), source.mount_point.clone()))
}

/// The paths the host must keep seeing written while a command runs in a
/// branch view, whatever the branch replaces around them.
///
/// - Agent Harbor's own state: **every** root [`ah_core::ah_state_roots`]
///   lists — the managed state root (agent homes, whose transcripts the
///   recorder reads from the host side), the configuration directory
///   (accounts, credential vault), the daemon database directory with the
///   logs, recordings, session reports and detached-run logs beside it, the
///   CLI state database directory and the caches. A launcher inside the view
///   still reads and writes all of them — a launch re-run in the view resolves
///   its `--branch` again from the daemon database — and a read of the clone's
///   copy is a read of the past (the branch it is in did not exist yet), a
///   write to it invisible to the daemon and lost with the branch. This list
///   once named three directories itself and missed the daemon database
///   (`~/.local/share/agent-harbor`, beside `~/.local/state/agent-harbor`),
///   which is why it now takes the one list every view shares. The roots are
///   created on the host first ([`ah_core::ensure_ah_state_roots_exist`]):
///   only an existing directory can be carried.
/// - Every known agent's configuration directory under the real user home, and
///   the directories holding its credential files. Managed agent homes link
///   their credentials back to these (`.credentials.json ->
///   ~/.claude/.credentials.json`), and an OAuth refresh written into the clone
///   would rotate the host's refresh token away. Credential files directly in
///   the home (`~/.claude.json`) are *not* carried: a file bind cannot be
///   replaced by an atomic rename, and those files hold settings, not tokens.
/// - The running executable, so an `ah` the launcher spawns by path is this
///   build, not the clone's (possibly older) copy of it.
///
/// Every entry is canonical (a carried path must not be a symlink) and exists;
/// [`plan_view_binding`] keeps only the ones the bind would cover.
pub fn launcher_live_paths() -> Vec<PathBuf> {
    ah_core::ensure_ah_state_roots_exist();
    let mut candidates: Vec<PathBuf> = ah_core::ah_state_roots();
    if let Ok(root) = crate::agent::start::ah_managed_state_root() {
        candidates.push(root);
    }
    if let Some(home) = ah_core::resolve_real_user_home() {
        for executor in crate::agent::start::every_local_agent_executor() {
            candidates.push(executor.config_dir(&home));
            for credential in executor.credential_paths() {
                if let Some(parent) = home.join(credential).parent() {
                    if parent != home {
                        candidates.push(parent.to_path_buf());
                    }
                }
            }
        }
    }
    let directories = candidates.into_iter().filter_map(|path| {
        let canonical = path.canonicalize().ok()?;
        canonical.is_dir().then_some(canonical)
    });
    let mut live: Vec<PathBuf> = directories.collect();
    if let Ok(exe) = std::env::current_exe().and_then(|exe| exe.canonicalize()) {
        // Already covered when it lives in a carried directory (a build in an
        // agent home's cargo target), and a file carried on its own could not
        // then be replaced by the next build there.
        if !live.iter().any(|dir| exe.starts_with(dir)) {
            live.push(exe);
        }
    }
    live.sort();
    live.dedup();
    live
}

/// The `sandbox-core` overlay that realises `binding`.
///
/// `sandbox-core` speaks `String`, so a non-UTF-8 path cannot cross into it;
/// that is reported rather than mangled.
#[cfg(target_os = "linux")]
pub fn overlay_for_binding(
    binding: &ViewBinding,
    branch_id: Option<String>,
) -> Result<sandbox_core::AgentHarborFsOverlayConfig> {
    let utf8 = |path: &Path| {
        path.to_str().map(str::to_string).ok_or_else(|| {
            anyhow::anyhow!(
                "cannot build a path-preserving branch view over the non-UTF-8 path {}",
                path.display()
            )
        })
    };
    Ok(sandbox_core::AgentHarborFsOverlayConfig {
        fuse_mount_path: utf8(&binding.bind_source)?,
        branch_view_path: utf8(&binding.bind_source)?,
        branch_id,
        bind_target: Some(utf8(&binding.bind_target)?),
        carried_host_paths: binding
            .carried_host_paths
            .iter()
            .map(|path| utf8(path))
            .collect::<Result<Vec<_>>>()?,
    })
}

/// Whether this process sees the branch's working copy at the visible path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewPresence {
    /// The visible path is the provider's working copy (same device and inode)
    /// — this process is inside the view, or the branch is not bound at all.
    Inside,
    /// Both paths exist and are different directories: this process sees the
    /// **source** at the visible path. Running here would run on the source.
    Outside,
    /// The comparison cannot be made (the provider path is not visible, as
    /// under a sandbox's private `/tmp` that did not carry it). Treated as a
    /// refusal by every caller: a launcher must not guess that it is isolated.
    Unverifiable(String),
}

/// Compare what `visible` and `provider` resolve to in this mount namespace.
///
/// This is the test the environment cannot fake: an inherited `AH_BRANCH_PATH`
/// says where the branch *would* be visible, and only the inode at that path
/// says whether it is. Measured before this check existed: an `ah sandbox`
/// started outside the view with the branch variables set ran on
/// `zfs_root/root/home` — the live dataset — with snapshots disabled, because
/// it trusted the variable.
pub fn view_presence(visible: &Path, provider: &Path) -> ViewPresence {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if visible == provider {
            return ViewPresence::Inside;
        }
        let identity = |path: &Path| std::fs::metadata(path).map(|m| (m.dev(), m.ino()));
        match (identity(visible), identity(provider)) {
            (Ok(a), Ok(b)) if a == b => ViewPresence::Inside,
            (Ok(_), Ok(_)) => ViewPresence::Outside,
            (Err(error), _) => ViewPresence::Unverifiable(format!(
                "the branch path {} is not accessible here: {error}",
                visible.display()
            )),
            (_, Err(error)) => ViewPresence::Unverifiable(format!(
                "the branch's working copy {} is not visible here: {error}",
                provider.display()
            )),
        }
    }
    #[cfg(not(unix))]
    {
        // Off Unix no view is ever bound ([`plan_branch_view`]), so the two
        // paths are the same path whenever a branch is entered.
        if visible == provider {
            ViewPresence::Inside
        } else {
            ViewPresence::Unverifiable(format!(
                "cannot compare {} with {} on this platform",
                visible.display(),
                provider.display()
            ))
        }
    }
}

/// Whether this process is inside the branch an inherited claim names
/// ([`inherited_branch_view`]) — the check every nested launcher makes before
/// it trusts the branch context.
///
/// - A branch bound over its source is checked by comparing the two paths
///   ([`view_presence`]).
/// - A branch presented at its provider path has only one path, and its name
///   proves nothing: `AH_BRANCH_PATH=<source>` alone (written by hand, by a
///   hook, or by an older launcher) would otherwise have been trusted as
///   "inside", and the launch would have run on the source tree with snapshots
///   disabled. It is checked against the fingerprint the exporting launcher
///   recorded ([`ENV_BRANCH_EXEC_INODE`]). Without one, or when the directory
///   there is a different one, the claim cannot be confirmed — and there is
///   no second path to build a view from — so it is
///   [`ViewPresence::Unverifiable`], which every caller refuses.
pub fn claim_presence(view: &BranchView) -> ViewPresence {
    match view {
        BranchView::BoundOverSourcePath {
            exec_path,
            source_path,
        } => view_presence(source_path, exec_path),
        BranchView::AtProviderPath(path) => {
            fingerprint_presence(path, std::env::var(ENV_BRANCH_EXEC_INODE).ok().as_deref())
        }
        BranchView::Interposed(view) => interpose_presence(view),
    }
}

/// [`claim_presence`] for an interpose branch: this process is inside it
/// when the interpose shim is loaded into it and binds it to the claimed
/// daemon branch. The variables alone prove nothing: a plain process with
/// them set sees the source, not the branch.
pub fn interpose_presence(view: &InterposeView) -> ViewPresence {
    let bound_to = std::env::var(ENV_INTERPOSE_BRANCH_ID).ok();
    if bound_to.as_deref() != Some(view.daemon_branch_id.as_str()) {
        return ViewPresence::Unverifiable(format!(
            "{ENV_INTERPOSE_BRANCH_ID} does not name the interpose branch {}",
            view.daemon_branch_id
        ));
    }
    if !interpose_shim_loaded() {
        return ViewPresence::Unverifiable(
            "the AgentHarborFS interpose shim is not loaded into this process, so it is not \
             bound to the interpose branch its environment names"
                .to_string(),
        );
    }
    ViewPresence::Inside
}

/// Whether the AgentHarborFS interpose shim is mapped into this process.
#[cfg(target_os = "linux")]
fn interpose_shim_loaded() -> bool {
    std::fs::read_to_string("/proc/self/maps")
        .is_ok_and(|maps| maps.contains("libagentharborfs_interpose_shim"))
}

/// Whether the AgentHarborFS interpose shim is preloaded into this process.
/// macOS has no `/proc/self/maps`; `dyld` loads what `DYLD_INSERT_LIBRARIES`
/// names into every image the shim can load into (`ah branch exec` refuses
/// to start any other).
#[cfg(not(target_os = "linux"))]
fn interpose_shim_loaded() -> bool {
    std::env::var("DYLD_INSERT_LIBRARIES")
        .is_ok_and(|value| value.contains("agentharborfs_interpose_shim"))
}

/// [`claim_presence`] for a branch at its provider path, given the exported
/// fingerprint.
pub fn fingerprint_presence(path: &Path, recorded: Option<&str>) -> ViewPresence {
    let Some(recorded) = recorded.filter(|value| !value.is_empty()) else {
        return ViewPresence::Unverifiable(format!(
            "{ENV_BRANCH_EXEC_INODE} is not set, so nothing confirms that {} is the branch's \
             working copy rather than the tree it was made from (the branch context was not \
             exported by `ah branch exec`/`ah <agent> --branch`)",
            path.display()
        ));
    };
    match directory_identity(path) {
        Some(actual) if actual == recorded => ViewPresence::Inside,
        Some(actual) => ViewPresence::Unverifiable(format!(
            "the directory at {} ({actual}) is not the working copy the branch was exported \
             with ({recorded})",
            path.display()
        )),
        None => ViewPresence::Unverifiable(format!(
            "the branch path {} is not an accessible directory here",
            path.display()
        )),
    }
}

/// The provider path of the path-preserving branch view this process is
/// inside, if it is inside one — for a sandbox started here to keep visible
/// across its private `/tmp`, so the launches inside that sandbox can still
/// confirm where they are.
pub fn provider_path_to_keep_visible() -> Option<PathBuf> {
    own_copy_origin().map(|(exec_path, _)| exec_path)
}

/// The copy of the path-preserving branch view this process is inside, at
/// its provider path, and the source path it is the copy of: for a sandbox
/// started here to place the copy's tree exactly
/// (`sandbox_core::Sandbox::with_own_copy_origin`).
pub fn own_copy_origin() -> Option<(PathBuf, PathBuf)> {
    match inherited_branch_view()? {
        BranchView::BoundOverSourcePath {
            exec_path,
            source_path,
        } if view_presence(&source_path, &exec_path) == ViewPresence::Inside => {
            Some((exec_path, source_path))
        }
        _ => None,
    }
}

/// The branch an outer launcher put this process in, from the branch context
/// variables — *claimed*, not verified; pair it with [`view_presence`].
///
/// `None` when no branch path is exported. A spec-spelled `AH_BRANCH_PATH`
/// without `AH_BRANCH_EXEC_PATH` (an older launcher, a hook) names a working
/// copy used at its own path — a claim [`claim_presence`] confirms only with
/// the exporting launcher's fingerprint.
pub fn inherited_branch_view() -> Option<BranchView> {
    let absolute =
        |key: &str| std::env::var_os(key).map(PathBuf::from).filter(|path| path.is_absolute());
    let visible = absolute(ENV_BRANCH_PATH);
    let provider = absolute(ENV_BRANCH_EXEC_PATH);
    if std::env::var(ENV_BRANCH_BINDING).ok().as_deref() == Some(BINDING_INTERPOSE) {
        let source_path = visible?;
        return Some(BranchView::Interposed(InterposeView {
            upper_path: provider.unwrap_or_else(|| source_path.clone()),
            source_path,
            endpoint: absolute(ENV_INTERPOSE_SOCKET)?,
            daemon_branch_id: std::env::var(ENV_INTERPOSE_BRANCH_ID).ok()?,
        }));
    }
    match (visible, provider) {
        (Some(visible), Some(provider)) if visible != provider => {
            Some(BranchView::BoundOverSourcePath {
                exec_path: provider,
                source_path: visible,
            })
        }
        (Some(path), _) | (None, Some(path)) => Some(BranchView::AtProviderPath(path)),
        (None, None) => None,
    }
}

/// Where the enclosing branch's working copy holds `path`, for a provider
/// that must snapshot that branch's current state (`specs/CLI/snapshot.md`
/// § `ah branch create`, "Parent").
///
/// Inside a branch bound over its source path, the source path shows the
/// branch only in this process's mount namespace. A provider whose snapshot
/// is taken by a daemon outside that namespace (the Btrfs snapshots daemon)
/// or by path inside a filesystem whose branches are directories
/// (AgentHarborFS) would otherwise capture the source the branch was made
/// from. The branch context names the provider path that a snapshot of this
/// branch must resolve (`AH_BRANCH_EXEC_PATH`), and the same relative path
/// under it is `path` inside the branch.
///
/// `None` when this process is not confirmed inside a branch bound over its
/// source ([`claim_presence`]), or `path` lies outside that source: the
/// caller then snapshots `path` itself, as for a root branch.
pub fn enclosing_provider_path(path: &Path) -> Option<PathBuf> {
    let view = inherited_branch_view()?;
    if claim_presence(&view) != ViewPresence::Inside {
        return None;
    }
    provider_path_within(&view, path)
}

/// [`enclosing_provider_path`] for a given view, without the presence check.
fn provider_path_within(view: &BranchView, path: &Path) -> Option<PathBuf> {
    match view {
        BranchView::BoundOverSourcePath {
            exec_path,
            source_path,
        } => {
            let relative = path.strip_prefix(source_path).ok()?;
            Some(if relative.as_os_str().is_empty() {
                exec_path.clone()
            } else {
                exec_path.join(relative)
            })
        }
        // An interpose branch is entered by binding, at the source path
        // itself: a provider resolves it through the daemon (the bound
        // process's own branch), not through another path.
        BranchView::AtProviderPath(_) | BranchView::Interposed(_) => None,
    }
}

/// Exit the way `status` says the command ended.
///
/// A signal death is re-raised on ourselves rather than turned into an exit
/// code, so the caller's shell reports "Terminated"/"Killed" for a command run
/// through `ah branch exec` exactly as it would for the command run directly
/// — a core-dumping signal too, without a core dump of this process's own.
/// The one rule every Agent Harbor launcher that stands in for its command
/// ends by: `crate::agent::launch_wait::exit_like`.
pub fn exit_like(status: std::process::ExitStatus) -> ! {
    crate::agent::launch_wait::exit_like(status)
}

/// Run `argv` inside the branch at the recorded provider cwd and never come back.
///
/// On success this process *becomes* the command (or exits with exactly its
/// status), which is what `ah branch exec`'s contract requires: stdio, the
/// controlling terminal and job control are the command's, its exit status is
/// reported unchanged, and Ctrl-C does not leave an orphan behind. An error is
/// returned only when the command could not be started.
pub async fn run_in_branch(
    ctx: &BranchContext<'_>,
    view: &BranchView,
    exec_cwd: &Path,
    argv: &[OsString],
) -> Result<std::convert::Infallible> {
    anyhow::ensure!(!argv.is_empty(), "no command to run in the branch");

    // Export the branch context into *our* environment: the command inherits
    // it, and — for the bound view — so does the launcher machinery, which
    // spawns the command through a fork rather than through `Command::env`.
    export_branch_env(ctx);

    let cwd = view.working_directory(exec_cwd)?;
    match view {
        BranchView::AtProviderPath(_) => exec_at_path(&cwd, argv),
        BranchView::Interposed(interposed) => {
            crate::branch_interpose::exec_bound(ctx.branch_id, interposed, &cwd, argv)
        }
        BranchView::BoundOverSourcePath {
            exec_path,
            source_path,
        } => {
            let status = run_in_bound_view(
                ctx.branch_id,
                exec_path,
                source_path,
                &cwd,
                argv,
                Vec::new(),
                &mut |_| {},
            )
            .await?;
            exit_like(status)
        }
    }
}

/// Replace this process with `argv`, running in `path`.
pub(crate) fn exec_at_path(path: &Path, argv: &[OsString]) -> Result<std::convert::Infallible> {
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
        let _handed_over = ah_proc_contain::launch_secrets::hand_to_rerun(&mut command)
            .context("handing the launch's secrets to the re-run")?;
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

/// Run the launcher that called this — the running `ah`, with this process's
/// own arguments — inside the path-preserving view of a branch, and return how
/// it ended: its exit status, and the stop signal this process received before
/// it ended, which the caller settles a session row it registered by
/// (`crate::agent::launch_wait::RerunOutcome`).
///
/// This is how `ah <agent> --branch` (and an agent launch whose prepared
/// workspace is a clone) puts the *whole* launch inside the view: the re-run
/// launcher finds itself inside the branch ([`view_presence`] answers
/// [`ViewPresence::Inside`]), starts its sandbox or its agent with the
/// repository path as the working directory, and needs no per-arm handling.
/// The branch context must already be exported, because that is how the
/// re-run launcher learns which branch it is in.
///
/// `/proc/self/exe` rather than the executable's path: inside the view that
/// path may resolve to the clone's copy of the binary, which is whatever was
/// there when the branch was created. `args` are the re-run's arguments —
/// this process's own, adjusted by the caller for where the re-run starts.
///
/// The agent's session ends when the agent does: whatever it left running in
/// the view (a backgrounded child, a detached helper) is stopped before this
/// returns, because it would keep the view — and the clone bound in it — alive
/// (see `leftovers`; `specs/Task-Resource-Management.md`, "Processes a session
/// leaves behind"). `ah branch exec` does not do this; what a user command
/// leaves running in a branch is the user's.
///
/// `hold` ([`hold_termination_signals`]) must already be in place: a
/// termination signal that arrived before the view was started means the
/// launch is not started at all and is reported as killed by that signal, and
/// one that arrives after the agent exited cuts the leftovers' `SIGTERM` grace
/// short instead of killing this process.
pub(crate) async fn reexec_in_bound_view(
    branch_id: &str,
    exec_path: &Path,
    source_path: &Path,
    args: Vec<OsString>,
    hold: &TerminationHold,
) -> Result<crate::agent::launch_wait::RerunOutcome> {
    let mut argv: Vec<OsString> = vec![OsString::from("/proc/self/exe")];
    argv.extend(args);
    // The re-run is started to die with this process, but it `exec`s the agent
    // from a worker thread, which loses that setting: name this process, so
    // the agent's `exec` re-arms it (`ah_agents::launcher_lifecycle`).
    // Safety: the launcher has not spawned anything that reads the
    // environment yet; this is the moment it hands its context to the re-run.
    unsafe {
        std::env::set_var(
            ah_agents::launcher_lifecycle::DIE_WITH_LAUNCHER_ENV,
            std::process::id().to_string(),
        )
    };
    #[cfg(target_os = "linux")]
    {
        if let Some(signal) = hold.requested() {
            // The caller asked this process to terminate before the agent
            // could be started: it is not started, and the launch ends as the
            // agent would have, killed by that signal.
            tracing::info!(
                signal,
                "termination requested before the branch view started"
            );
            return Ok(crate::agent::launch_wait::RerunOutcome {
                status: std::os::unix::process::ExitStatusExt::from_raw(signal),
                stop_signal: Some(signal),
            });
        }
        // What this process holds for the launch: the re-run starts over from
        // its arguments and reads it again. The view forks the re-run, which
        // has the pipe open when `started` is called.
        let mut handed_over = ah_proc_contain::launch_secrets::hand_to_forked_rerun()
            .context("handing the launch's secrets to the re-run")?;
        let handed_over_env = handed_over
            .iter()
            .map(|read| {
                (
                    ah_proc_contain::launch_secrets::FD_ENV.to_string(),
                    std::os::fd::AsRawFd::as_raw_fd(read).to_string(),
                )
            })
            .collect();
        let leftovers = leftovers::SessionLeftovers::adopt();
        let status = run_in_bound_view(
            branch_id,
            exec_path,
            source_path,
            source_path,
            &argv,
            handed_over_env,
            &mut |pid| {
                drop(handed_over.take());
                leftovers.session_started(pid);
                // `sandbox-core` forwards termination signals to the agent from
                // now on. One that arrived between the check above and that point
                // was only recorded: hand it over, so it is not lost.
                if let Some(signal) = hold.requested() {
                    // SAFETY: kill(2) on our own unreaped child.
                    unsafe { libc::kill(pid as libc::pid_t, signal) };
                }
            },
        )
        .await;
        // Whether this process was told to stop before the session ended: a
        // signal received while `sandbox-core` forwarded it to the re-run
        // (`termination_signal_received_while_forwarding`; the re-run's own
        // status does not say so — an agent that traps `SIGTERM` exits with a
        // code of its own), else one the hold recorded before the forwarding
        // started or after it ended. Read now, before the leftovers' teardown,
        // during which a signal only makes the teardown hurry.
        let stop_signal = sandbox_core::process::termination_signal_received_while_forwarding()
            .or_else(|| hold.requested());
        let remaining = leftovers.stop(hold).await;
        if !remaining.is_empty() {
            // A user-facing report (`specs/Logging-Guidelines.md`, "CLI user
            // interface output"); `leftovers` has already logged it.
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!(
                    "warning: processes the agent left in branch {branch_id} are still running \
                     after SIGKILL: {remaining:?}"
                );
            }
        }
        status.map(|status| crate::agent::launch_wait::RerunOutcome {
            status,
            stop_signal,
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = hold;
        run_in_bound_view(
            branch_id,
            exec_path,
            source_path,
            source_path,
            &argv,
            Vec::new(),
            &mut |_| {},
        )
        .await
        .map(|status| crate::agent::launch_wait::RerunOutcome {
            status,
            stop_signal: None,
        })
    }
}

/// Run `argv` with the branch bound over its source and the separate launch cwd,
/// in this process's environment and `env`.
///
/// What is bound is planned by [`plan_view_binding`] from this process's mount
/// table: the clone's dataset root over the source dataset's mount point when
/// the working copy is a dataset clone, the working copy over the repository
/// otherwise, with mounts below the bind and [`launcher_live_paths`] carried
/// across it.
///
/// This calls the product's existing path-preservation machinery rather than
/// adding a second one: [`sandbox_core::AgentHarborFsOverlayConfig`] is the same
/// configuration `crate::sandbox` builds for a ZFS/Btrfs `cow-overlay`
/// workspace, and `sandbox-core` performs the `CLONE_NEWUSER|CLONE_NEWNS`
/// unshare, the propagation change on `/`, and the bind. The difference is the
/// scope: a branch view is filesystem isolation only, so
/// [`MountNamespaceScope::PathPreservingViewOnly`] makes `/` a recursive
/// *slave* (`MS_REC|MS_SLAVE`) where the sandbox makes it recursively private,
/// and stops before the sandbox's process-isolation mounts (`/proc`, a private
/// `/tmp`, tmpfs masks over the user's credential directories, hidden devices).
/// Slave keeps the bind from leaking out to the host and lets the host's later
/// unmounts reach the view, so a long-running command does not pin every mount
/// the host had when it started. Process isolation remains the separate
/// `ah sandbox` layer that stacks on top of this one.
///
/// `ah session run` enters a snapshot session's workspace through this same
/// view (`crate::session_run`): the session's clone bound over its source
/// path, with the caller's rights and environment, so a workspace tool sees
/// the agent's files at the agent's paths.
#[cfg(target_os = "linux")]
pub(crate) async fn run_in_bound_view(
    branch_id: &str,
    exec_path: &Path,
    source_path: &Path,
    cwd: &Path,
    argv: &[OsString],
    env: Vec<(String, String)>,
    started: &mut (dyn FnMut(u32) + Send),
) -> Result<std::process::ExitStatus> {
    use sandbox_core::namespaces::NamespaceConfig;
    use sandbox_core::{MountNamespaceScope, ProcessConfig, Sandbox};

    let mounts = read_mount_table()?;
    let binding = plan_view_binding(exec_path, source_path, &mounts, &launcher_live_paths(), &[])?;
    tracing::debug!(
        bind_source = %binding.bind_source.display(),
        bind_target = %binding.bind_target.display(),
        working_dir = %cwd.display(),
        carried = ?binding.carried_host_paths,
        "entering the path-preserving branch view"
    );
    let overlay = overlay_for_binding(&binding, Some(branch_id.to_string()))?;
    let working_dir = cwd.to_str().map(str::to_string).ok_or_else(|| {
        anyhow::anyhow!(
            "cannot run in the non-UTF-8 working directory {}",
            cwd.display()
        )
    })?;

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
        working_dir: Some(working_dir),
        // Inherited, not replaced: the branch context was exported into this
        // process before we got here, and `ah branch exec` is a launcher, not a
        // sandbox — stripping the caller's environment would break the very
        // commands the spec shows being stacked on it.
        env,
        tmpfs_size: None,
        net_isolation: false,
        allow_internet: true,
        agentharborfs_overlay: Some(overlay),
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: true,
        init_files: Vec::new(),
        egress_allowlist_ips: Vec::new(),
        egress_allowlist_hosts: Vec::new(),
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    // This process is only the command's stand-in, and its callers know only
    // its PID: a `SIGTERM` from a daemon stopping a session, or a `SIGHUP`
    // from a closed terminal, is passed on to the command instead of killing
    // this process and orphaning the command, and a launcher that prepared
    // the branch's clone still removes it afterwards. If this process is
    // killed outright, the command dies with it rather than keep working in a
    // clone the resource reaper is about to reclaim.
    let mut sandbox = Sandbox::with_namespace_config(namespace_config)
        .with_process_config(process_config)
        .with_mount_namespace_scope(MountNamespaceScope::PathPreservingViewOnly)
        .with_launcher_lifecycle();

    sandbox.exec_process_status_observed(started).await.map_err(|error| {
        anyhow::anyhow!(
            "failed to run the command with the branch working copy {} bound over {}: {error}",
            exec_path.display(),
            source_path.display()
        )
    })
}

#[cfg(not(target_os = "linux"))]
pub(crate) async fn run_in_bound_view(
    _branch_id: &str,
    exec_path: &Path,
    source_path: &Path,
    _cwd: &Path,
    _argv: &[OsString],
    _env: Vec<(String, String)>,
    _started: &mut (dyn FnMut(u32) + Send),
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
    /// A path inside a branch bound over its source maps to the same
    /// relative path under the branch's provider path; a path outside the
    /// source, or a branch at its provider path (nothing is bound over the
    /// source), maps to nothing.
    #[test]
    fn a_path_inside_a_bound_branch_maps_to_its_provider_path() {
        let view = BranchView::BoundOverSourcePath {
            exec_path: PathBuf::from("/mnt/btrfs/ah_workspace_b"),
            source_path: PathBuf::from("/mnt/btrfs/ws"),
        };
        assert_eq!(
            provider_path_within(&view, Path::new("/mnt/btrfs/ws")),
            Some(PathBuf::from("/mnt/btrfs/ah_workspace_b"))
        );
        assert_eq!(
            provider_path_within(&view, Path::new("/mnt/btrfs/ws/sub/dir")),
            Some(PathBuf::from("/mnt/btrfs/ah_workspace_b/sub/dir"))
        );
        assert_eq!(
            provider_path_within(&view, Path::new("/mnt/btrfs/other")),
            None
        );
        assert_eq!(
            provider_path_within(&view, Path::new("/mnt/btrfs/wsx")),
            None
        );
        let at_provider = BranchView::AtProviderPath(PathBuf::from("/tmp/worktree"));
        assert_eq!(
            provider_path_within(&at_provider, Path::new("/tmp/worktree")),
            None
        );
    }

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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    /// A launcher attaching to a branch works where the branch is **visible**.
    ///
    /// This used to be the opposite rule — `launcher_working_directory`
    /// returned the provider path, on the reasoning that a launcher "cannot take"
    /// the bound presentation — and that is what put every agent session in a
    /// ZFS branch under `/tmp/ah-zfs-clones/…`, where the dev shell keyed its
    /// cargo target directory by the clone path and every session built cold.
    /// A launcher now enters the view itself (`reexec_in_bound_view`), so the
    /// visible path is both its working directory and the agent's.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_launcher_attaching_to_a_branch_works_at_the_visible_path() {
        let bound = BranchView::BoundOverSourcePath {
            exec_path: PathBuf::from("/tmp/ah-zfs-clones/clone/repo"),
            source_path: PathBuf::from("/srv/repo"),
        };
        assert_eq!(bound.visible_path(), Path::new("/srv/repo"));
        assert_eq!(
            bound.provider_path(),
            Path::new("/tmp/ah-zfs-clones/clone/repo"),
            "the provider path stays recorded: it is what the view is bound from and what a \
             snapshot of the branch resolves"
        );
        let at_provider = BranchView::AtProviderPath(PathBuf::from("/w/worktrees/branch-1"));
        assert_eq!(at_provider.visible_path(), at_provider.provider_path());
    }

    fn mount(point: &str, root: &str, fs_type: &str, source: &str) -> MountEntry {
        MountEntry {
            mount_point: PathBuf::from(point),
            root: PathBuf::from(root),
            fs_type: fs_type.to_string(),
            source: source.to_string(),
        }
    }

    /// The real mount table of a host where `/home` is a ZFS dataset and an
    /// agent branch of it is mounted under `/tmp/ah-zfs-clones`.
    fn zfs_home_host() -> Vec<MountEntry> {
        vec![
            mount("/", "/", "zfs", "zfs_root/root"),
            mount("/tmp", "/", "tmpfs", "tmpfs"),
            mount("/home", "/", "zfs", "zfs_root/root/home"),
            mount(
                "/home/u/.cache/agent-harbor/btrfs_mount",
                "/",
                "btrfs",
                "/dev/loop99",
            ),
            mount(
                "/tmp/ah-zfs-clones/clone",
                "/",
                "zfs",
                "zfs_root/root/home-ah_branch_1",
            ),
        ]
    }

    /// `mountinfo` is parsed by field position, with its octal escapes undone,
    /// so a mount point with a space in it is still the right path.
    #[test]
    #[serial_test::parallel(env)]
    fn test_mountinfo_is_parsed_with_escapes_and_optional_fields() {
        let text = "\
36 1 0:30 / / rw,relatime shared:1 - zfs zfs_root/root rw,xattr
94 36 0:51 / /home rw,noatime shared:40 - zfs zfs_root/root/home rw
120 94 0:52 /zahary/ah/dev /tmp/a\\040b rw master:3 shared:7 - zfs zfs_root/root/home-x rw
garbage line without separator
";
        let mounts = parse_mountinfo(text);
        assert_eq!(mounts.len(), 3, "the malformed line is skipped, not fatal");
        assert_eq!(mounts[1], mount("/home", "/", "zfs", "zfs_root/root/home"));
        assert_eq!(
            mounts[2],
            mount("/tmp/a b", "/zahary/ah/dev", "zfs", "zfs_root/root/home-x"),
            "two optional fields, and an escaped space in the mount point"
        );
    }

    /// The task's defect B: binding only `--cwd` left the repository's
    /// siblings live (or, under a private `/tmp`, missing). A ZFS clone is
    /// bound **whole**, over the dataset's mount point, with the repository as
    /// the working directory inside it.
    ///
    /// @tag ah-cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_zfs_clone_is_bound_over_the_whole_source_dataset() {
        let binding = plan_view_binding(
            Path::new("/tmp/ah-zfs-clones/clone/u/m/dev/runquota"),
            Path::new("/home/u/m/dev/runquota"),
            &zfs_home_host(),
            &[],
            &[],
        )
        .expect("plan");
        assert_eq!(binding.bind_source, Path::new("/tmp/ah-zfs-clones/clone"));
        assert_eq!(binding.bind_target, Path::new("/home"));
        assert_eq!(binding.working_dir, Path::new("/home/u/m/dev/runquota"));
        assert_eq!(
            binding.carried_host_paths,
            vec![PathBuf::from("/home/u/.cache/agent-harbor/btrfs_mount")],
            "a mount below the dataset root is not part of the clone; it is carried with its \
             host content instead of being covered"
        );
    }

    /// The launcher's own state stays where the host reads it, and nothing
    /// inside (or containing) the repository is ever carried: the repository is
    /// exactly what the branch replaces.
    #[test]
    #[serial_test::parallel(env)]
    fn test_live_paths_are_carried_only_outside_the_repository() {
        let live = [
            PathBuf::from("/home/u/.agent-harbor"),
            PathBuf::from("/home/u/.claude"),
            PathBuf::from("/home/u/m/dev/runquota/.state"), // inside the repo
            PathBuf::from("/home/u"),                       // contains the repo
            PathBuf::from("/var/lib/elsewhere"),            // not covered by the bind
        ];
        let binding = plan_view_binding(
            Path::new("/tmp/ah-zfs-clones/clone/u/m/dev/runquota"),
            Path::new("/home/u/m/dev/runquota"),
            &zfs_home_host(),
            &live,
            &[],
        )
        .expect("plan");
        assert_eq!(
            binding.carried_host_paths,
            vec![
                PathBuf::from("/home/u/.agent-harbor"),
                PathBuf::from("/home/u/.cache/agent-harbor/btrfs_mount"),
                PathBuf::from("/home/u/.claude"),
            ]
        );
    }

    /// A mount inside the repository — a ZFS child dataset at `target/`, say —
    /// is neither in the clone nor carriable without sending the command's
    /// writes to the host. The view is refused, naming the mount.
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_mount_inside_the_repository_refuses_the_view() {
        let mut mounts = zfs_home_host();
        mounts.push(mount(
            "/home/u/m/dev/runquota/target",
            "/",
            "zfs",
            "zfs_root/root/home/target",
        ));
        let error = plan_view_binding(
            Path::new("/tmp/ah-zfs-clones/clone/u/m/dev/runquota"),
            Path::new("/home/u/m/dev/runquota"),
            &mounts,
            &[],
            &[],
        )
        .expect_err("a child dataset inside the repository must be refused");
        let message = format!("{error:#}");
        assert!(
            message.contains("/home/u/m/dev/runquota/target"),
            "{message}"
        );
        assert!(message.contains("child datasets"), "{message}");
    }

    /// A mount point that is not UTF-8 is kept byte for byte. Decoded lossily
    /// it became a path with U+FFFD in it, which does not exist: the sandbox
    /// skipped it as "nothing to carry", and the bind silently covered that
    /// host mount (or lifted that tmpfs mask). Kept exactly, it is carried —
    /// or, since `sandbox-core` speaks UTF-8, the view is refused naming it.
    ///
    /// @tag ah-cli
    /// @tag unit
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_non_utf8_mount_point_is_kept_exactly_and_refused_not_dropped() {
        use std::os::unix::ffi::OsStrExt;
        let mut text = b"94 36 0:51 / /home rw shared:40 - zfs zfs_root/root/home rw\n\
121 94 0:53 / /home/u/caf"
            .to_vec();
        text.push(0xE9); // Latin-1 e-acute: not UTF-8
        text.extend_from_slice(b"\\040x rw - tmpfs tmpfs rw\n");
        text.extend_from_slice(
            b"130 36 0:60 / /tmp/ah-zfs-clones/clone rw - zfs zfs_root/root/home-ah rw\n",
        );
        let mounts = parse_mountinfo_bytes(&text);
        assert_eq!(mounts.len(), 3);
        let mut expected = b"/home/u/caf".to_vec();
        expected.push(0xE9);
        expected.extend_from_slice(b" x");
        assert_eq!(
            mounts[1].mount_point.as_os_str().as_bytes(),
            expected.as_slice(),
            "the mount point is the exact bytes, with the escaped space undone"
        );
        assert!(mounts[1].mount_point.to_str().is_none());

        let binding = plan_view_binding(
            Path::new("/tmp/ah-zfs-clones/clone/u/repo"),
            Path::new("/home/u/repo"),
            &mounts,
            &[],
            &[],
        )
        .expect("plan");
        assert_eq!(
            binding.carried_host_paths,
            vec![mounts[1].mount_point.clone()],
            "the host mount below the dataset root is carried"
        );
        #[cfg(target_os = "linux")]
        {
            let error = overlay_for_binding(&binding, None)
                .expect_err("a non-UTF-8 carried path cannot cross into sandbox-core");
            assert!(format!("{error:#}").contains("non-UTF-8"), "{error:#}");
        }
    }

    /// A sandbox's `--mount-rw` paths persist to the host
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1). Under a bind
    /// over the whole dataset they were covered, and their writes went into
    /// the clone. Beside the repository they are carried; one that contains
    /// the repository keeps the bind narrow (carrying it would carry the
    /// repository back); one inside the repository is the branch's.
    ///
    /// @tag ah-cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_sandbox_rw_paths_keep_persisting_to_the_host() {
        let exec = Path::new("/tmp/ah-zfs-clones/clone/u/m/dev/runquota");
        let source = Path::new("/home/u/m/dev/runquota");
        let beside = [
            PathBuf::from("/home/u/.cargo"),
            PathBuf::from("/home/u/m/dev/runquota/target"), // inside: the branch's
            PathBuf::from("/var/cache/shared"),             // not covered at all
        ];
        let binding =
            plan_view_binding(exec, source, &zfs_home_host(), &[], &beside).expect("plan");
        assert_eq!(
            binding.bind_target,
            Path::new("/home"),
            "still the whole dataset"
        );
        assert_eq!(
            binding.carried_host_paths,
            vec![
                PathBuf::from("/home/u/.cache/agent-harbor/btrfs_mount"),
                PathBuf::from("/home/u/.cargo"),
            ]
        );

        for containing in ["/home/u", "/home"] {
            let binding = plan_view_binding(
                exec,
                source,
                &zfs_home_host(),
                &[],
                &[PathBuf::from(containing)],
            )
            .expect("plan");
            assert_eq!(
                (binding.bind_source.as_path(), binding.bind_target.as_path()),
                (exec, source),
                "--mount-rw {containing} contains the repository: only the repository is the \
                 branch's, the rest of {containing} stays the host's"
            );
        }
    }

    /// A branch presented at its provider path has one path, and its name
    /// proves nothing: `AH_BRANCH_PATH=<source>` alone was trusted as "inside"
    /// and the launch ran on the source with snapshots disabled. It is
    /// confirmed only by the fingerprint its launcher exported.
    ///
    /// @tag ah-cli
    /// @tag unit
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_branch_at_its_provider_path_is_confirmed_by_fingerprint_not_name() {
        let root = tempfile::TempDir::new().expect("temp root");
        let working_copy = root.path().join("worktree");
        let other = root.path().join("source");
        std::fs::create_dir_all(&working_copy).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let fingerprint = directory_identity(&working_copy).expect("fingerprint");

        assert!(matches!(
            fingerprint_presence(&working_copy, None),
            ViewPresence::Unverifiable(reason) if reason.contains(ENV_BRANCH_EXEC_INODE)
        ));
        assert_eq!(
            fingerprint_presence(&working_copy, Some(&fingerprint)),
            ViewPresence::Inside
        );
        assert!(
            matches!(
                fingerprint_presence(&other, Some(&fingerprint)),
                ViewPresence::Unverifiable(_)
            ),
            "a different directory at the claimed path is not the branch"
        );

        // The launcher that exports the context records the fingerprint, and
        // the pre-create context (no working copy yet) removes it.
        let ctx = BranchContext::at_provider_path("branch-1", &working_copy, "git", None);
        assert_eq!(
            env_of(&branch_env(&ctx), ENV_BRANCH_EXEC_INODE)
                .map(|v| v.to_string_lossy().into_owned()),
            Some(fingerprint)
        );
        assert!(is_removed(
            &branch_env(&BranchContext::before_allocation("branch-1", None)),
            ENV_BRANCH_EXEC_INODE
        ));
    }

    /// Shapes that are not a dataset clone of the source keep the narrow bind:
    /// a Btrfs snapshot subvolume is the repository and nothing more, a dataset
    /// mounted at `/` cannot be bound over in place, and a working copy that is
    /// a bind of a subtree exposes no dataset root.
    #[test]
    #[serial_test::parallel(env)]
    fn test_only_a_dataset_clone_widens_the_bind() {
        let narrow = |exec: &str, source: &str, mounts: &[MountEntry]| {
            let binding = plan_view_binding(Path::new(exec), Path::new(source), mounts, &[], &[])
                .expect("plan");
            assert_eq!(
                (binding.bind_source.as_path(), binding.bind_target.as_path()),
                (Path::new(exec), Path::new(source)),
                "{exec} over {source} must stay a narrow bind"
            );
        };
        let btrfs = vec![
            mount("/", "/", "ext4", "/dev/sda1"),
            mount("/srv", "/", "btrfs", "/dev/sdb"),
        ];
        narrow("/srv/ah_workspace_1", "/srv/repo", &btrfs);

        let root_dataset = vec![
            mount("/", "/", "zfs", "rpool/root"),
            mount("/tmp/ah-zfs-clones/c", "/", "zfs", "rpool/root-ah_branch"),
        ];
        narrow("/tmp/ah-zfs-clones/c/srv/repo", "/srv/repo", &root_dataset);

        let mut subtree = zfs_home_host();
        subtree.push(mount(
            "/tmp/carried/u/repo",
            "/u/repo",
            "zfs",
            "zfs_root/root/home-ah_branch_1",
        ));
        narrow("/tmp/carried/u/repo", "/home/u/repo", &subtree);
    }

    /// Presence is decided by inode: the same directory is inside, two
    /// different directories are outside (the visible path is the source), and
    /// a provider path this process cannot see is unverifiable — never assumed.
    #[test]
    #[serial_test::parallel(env)]
    fn test_view_presence_compares_inodes_not_names() {
        let root = tempfile::TempDir::new().expect("temp root");
        let source = root.path().join("source");
        let clone = root.path().join("clone");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&clone).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&clone, root.path().join("alias")).unwrap();

        assert_eq!(view_presence(&source, &source), ViewPresence::Inside);
        // Two directories are told apart by inode, which only Unix compares
        // here; off Unix (where no view is ever bound) two different paths are
        // unverifiable, which every caller refuses, never assumed outside.
        #[cfg(unix)]
        assert_eq!(view_presence(&source, &clone), ViewPresence::Outside);
        #[cfg(not(unix))]
        assert!(matches!(
            view_presence(&source, &clone),
            ViewPresence::Unverifiable(_)
        ));
        #[cfg(unix)]
        assert_eq!(
            view_presence(&root.path().join("alias"), &clone),
            ViewPresence::Inside,
            "two names for one directory are one directory"
        );
        assert!(matches!(
            view_presence(&source, &root.path().join("hidden-by-a-private-tmp")),
            ViewPresence::Unverifiable(_)
        ));
    }

    /// `none` is not a provider name the spec lists, and exporting it would
    /// switch snapshotting *off* rather than say "unknown". It is removed, as is
    /// any other unrecognized value.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

        // Btrfs snapshots and AgentHarborFS views are presented at the
        // repository path the same way.
        for provider in ["btrfs", "agentharborfs"] {
            assert_eq!(
                matches!(
                    plan_branch_view(clone, source_path, provider),
                    BranchView::BoundOverSourcePath { .. }
                ),
                cfg!(target_os = "linux"),
                "{provider}"
            );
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

    /// **Every Agent Harbor store a launcher in a view touches is carried.**
    ///
    /// The 2026-10-16 defect: in the default layout (no `AH_HOME`, no XDG
    /// overrides) the daemon database lives in `~/.local/share/agent-harbor`,
    /// which this list did not name — it named `~/.local/state/agent-harbor`
    /// (`Database::default_base_dir`, the CLI's `state.db`) and called that
    /// "the database directory". A launch re-run in a ZFS branch view of the
    /// home dataset therefore resolved its `--branch` from the clone's stale
    /// copy and failed with "no branch on this host". Each store is checked
    /// through **its own resolver**, then through [`plan_view_binding`] over a
    /// mount table in which that home is the cloned dataset.
    ///
    /// @tag ah-cli
    /// @tag unit
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial(env)]
    fn test_every_ah_store_in_the_default_layout_is_carried_across_a_home_view() {
        let _env = crate::test_env::EnvSnapshot::take();
        let base = tempfile::TempDir::new().expect("base");
        let dataset = base.path().canonicalize().expect("canonical base");
        let home = dataset.join("home");
        std::fs::create_dir_all(&home).expect("home");
        let saved: Vec<(&str, Option<std::ffi::OsString>)> = [
            "HOME",
            "AH_HOME",
            "_AH_TEST_HOME",
            "AH_DEV_MODE",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "AH_CACHE_HOME",
            "AH_DAEMON_DB_PATH",
            "AH_RECORDINGS_DIR",
            "AH_DETACHED_RUNS_DIR",
        ]
        .into_iter()
        .map(|key| (key, std::env::var_os(key)))
        .collect();
        for (key, _) in &saved {
            std::env::remove_var(key);
        }
        std::env::set_var("HOME", &home);

        let live = launcher_live_paths();
        let stores = [
            ah_local_db::Database::default_daemon_path().expect("daemon db"),
            ah_local_db::Database::default_path().expect("state db"),
            ah_logging::get_standard_log_path(),
            crate::detach::detached_run_dir("session").expect("detached run dir"),
            ah_core::session_report_file::session_recordings_root().join("session"),
            crate::agent::start::ah_managed_state_root().expect("state root").join("x"),
            ah_core::ah_base_config_dir().expect("config dir").join("accounts.toml"),
        ];
        let mut mounts = vec![
            mount("/", "/", "zfs", "zfs_root/root"),
            mount(
                dataset.to_str().expect("utf-8"),
                "/",
                "zfs",
                "zfs_root/test",
            ),
            mount(
                "/tmp/ah-zfs-clones/c",
                "/",
                "zfs",
                "zfs_root/test-ah_branch_1",
            ),
        ];
        mounts.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
        let rel = home.strip_prefix(&dataset).expect("rel").join("repo");
        let binding = plan_view_binding(
            &Path::new("/tmp/ah-zfs-clones/c").join(&rel),
            &dataset.join(&rel),
            &mounts,
            &live,
            &[],
        );

        for (key, value) in saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let binding = binding.expect("plan");
        assert_eq!(
            binding.bind_target, dataset,
            "the home's dataset is bound whole"
        );
        for store in &stores {
            assert!(
                store.starts_with(&home),
                "fixture: {} must resolve inside the test home",
                store.display()
            );
            assert!(
                binding.carried_host_paths.iter().any(|carried| store.starts_with(carried)),
                "{} is Agent Harbor state, but a view over its home carries only {:?}: a \
                 launcher in the view would use the clone's copy",
                store.display(),
                binding.carried_host_paths
            );
        }
        assert!(
            !binding.carried_host_paths.iter().any(|carried| carried == &home),
            "the home itself is never carried"
        );
    }
}
