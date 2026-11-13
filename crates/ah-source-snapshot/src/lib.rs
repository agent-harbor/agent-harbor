// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bounded, isolated Git source-state snapshots for untrusted worktrees.
//!
//! Consumers such as `test-in-vm` and dependency-first image builders must not
//! expose a host checkout to a guest or copy the host's Git administration
//! directory. This crate creates a fresh checkout containing only:
//!
//! - the current `HEAD` commit and the trees/blobs needed to inspect it;
//! - objects referenced by the current index;
//! - current bytes for paths that remain tracked in the index; and
//! - equivalent fresh shallow repositories for every tracked submodule.
//!
//! Repository configuration, remotes, credentials, hooks, alternates, reflogs,
//! and worktree administration paths are deliberately not copied. The generated
//! checkout is self-contained and can be archived into an isolated VM without
//! retaining any dependency on the host object store.

#![deny(missing_docs)]
#![deny(unsafe_code)]

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use anyhow::{Context, Result, bail, ensure};
use std::collections::{BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
// `CString` is used only by the `#[cfg(unix)]` `c_path_component`; the Windows
// traversal encodes components as UTF-16 `UNICODE_STRING`s instead.
#[cfg(unix)]
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
#[cfg(unix)]
use std::os::unix::io::{AsRawFd, FromRawFd};

// The Windows counterparts of `openat` / `fstatat` / `readlinkat`. This is the
// crate's only FFI boundary and the only module allowed to use `unsafe`.
#[cfg(windows)]
mod winat;

const SOURCE_SNAPSHOT_FORMAT_VERSION: u32 = 1;
const MAX_SUBMODULE_DEPTH: usize = 32;
const MAX_SYMLINK_TARGET_BYTES: usize = 1024 * 1024;
const ALLOWED_INDEX_MODES: &[&str] = &["100644", "100755", "120000", "160000"];
const ALLOWED_TREE_MODES: &[&str] = &["040000", "100644", "100755", "120000", "160000"];

/// Aggregate measurements for one generated source-state snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsolatedGitSnapshotStats {
    /// Snapshot format version used to materialize the checkout.
    pub format_version: u32,
    /// Number of fresh Git repositories, including the superproject.
    pub repository_count: usize,
    /// Number of stage-zero index entries across all repositories.
    pub tracked_entry_count: usize,
    /// Number of tracked regular files or symlinks present in the generated
    /// working trees. Tracked deletions are intentionally not counted here.
    pub materialized_entry_count: usize,
    /// Total bytes occupied by generated `.git` directories.
    pub git_metadata_bytes: u64,
    /// Bytes occupied by generated packfiles under `.git/objects/pack`.
    pub pack_bytes: u64,
}

/// Measurements and identity for one repository in a generated snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRepositoryStats {
    /// Repository path relative to the snapshot superproject. An empty path is
    /// the superproject itself.
    pub relative_path: PathBuf,
    /// Exact host worktree `HEAD` copied into the generated repository.
    pub head_oid: String,
    /// Object format used by the repository (`sha1` or `sha256`).
    pub object_format: String,
    /// Number of stage-zero entries rebuilt in this repository's index.
    pub tracked_entry_count: usize,
    /// Number of current tracked worktree entries materialized for this
    /// repository.
    pub materialized_entry_count: usize,
    /// Total size of this repository's fresh `.git` directory.
    pub git_metadata_bytes: u64,
    /// Packfile bytes retained by this repository.
    pub pack_bytes: u64,
}

/// An owned, temporary, self-contained Git checkout ready for VM transfer.
///
/// The checkout remains available until this value is dropped. Callers should
/// archive [`Self::workspace_path`] rather than the temporary parent directory.
#[derive(Debug)]
pub struct IsolatedGitSnapshot {
    root: TempDir,
    workspace_path: PathBuf,
    stats: IsolatedGitSnapshotStats,
    repositories: Vec<SnapshotRepositoryStats>,
}

impl IsolatedGitSnapshot {
    /// Return the generated superproject working-tree path.
    #[must_use]
    pub fn workspace_path(&self) -> &Path {
        &self.workspace_path
    }

    /// Return aggregate source-state measurements.
    #[must_use]
    pub fn stats(&self) -> &IsolatedGitSnapshotStats {
        &self.stats
    }

    /// Return per-repository identity and size measurements.
    #[must_use]
    pub fn repositories(&self) -> &[SnapshotRepositoryStats] {
        &self.repositories
    }

    /// Return the temporary root that owns the generated checkout.
    ///
    /// This is primarily useful for durable diagnostics. It must not be sent to
    /// the guest because it also contains transient pack-generation scratch
    /// space.
    #[must_use]
    pub fn temporary_root(&self) -> &Path {
        self.root.path()
    }
}

#[derive(Clone, Debug)]
struct IndexEntry {
    mode: String,
    oid: String,
    path: PathBuf,
}

#[derive(Clone, Debug)]
struct ObjectTypeRequest {
    oid: String,
    expected_type: &'static str,
    description: String,
}

const BATCH_CHECK_STDERR_LIMIT: usize = 64 * 1024;

#[cfg(test)]
thread_local! {
    static BATCH_CHECK_PROCESS_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl IndexEntry {
    fn is_gitlink(&self) -> bool {
        self.mode == "160000"
    }
}

#[derive(Debug)]
struct RepositorySource {
    host_path: PathBuf,
    relative_path: PathBuf,
    head_oid: String,
    object_format: String,
    index_bytes: Vec<u8>,
    entries: Vec<IndexEntry>,
    boundary_commits: BTreeSet<String>,
    core_filemode: bool,
    core_ignorecase: bool,
    core_symlinks: bool,
    root_identity: FileIdentity,
    safe_fsmonitor_hook: PathBuf,
}

/// Filesystem identity of one object, used only for equality.
///
/// `device` is `st_dev` on unix and `BY_HANDLE_FILE_INFORMATION::
/// dwVolumeSerialNumber` on Windows; `inode` is `st_ino` on unix and the NTFS
/// file ID on Windows. Both halves are opaque to this crate and are never
/// compared across hosts or persisted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u128,
}

/// Platform-independent classification of a tracked worktree object, always
/// derived without following the final path component.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrackedEntryKind {
    Directory,
    Regular,
    Symlink,
    /// Anything a Git tree cannot express: FIFOs, sockets and devices on unix;
    /// junctions (`IO_REPARSE_TAG_MOUNT_POINT`), OneDrive placeholders,
    /// AppExecLinks and every other reparse tag on Windows.
    Unsupported,
}

/// The cross-platform subset of `stat(2)` this crate relies on.
///
/// Every field is read without following symbolic links or reparse points, and
/// every field is compared only against another value read from the same host
/// during the same snapshot. Nothing here is interpreted or persisted, so the
/// differing units between platforms (nanoseconds on unix, 100-nanosecond NT
/// ticks on Windows) are irrelevant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TrackedMetadata {
    kind: TrackedEntryKind,
    identity: FileIdentity,
    /// `st_nlink` / `FILE_STAT_INFORMATION::NumberOfLinks`.
    ///
    /// Exact on ext4/APFS/XFS and on NTFS/ReFS. On FAT and exFAT it is always
    /// 1, which is correct because those filesystems have no hard links. Over
    /// SMB some servers report 1 unconditionally, so hard-link rejection is
    /// best-effort on a network worktree — a narrowing versus `st_nlink` that
    /// only affects network paths.
    link_count: u64,
    length: u64,
    /// Last data modification, in platform ticks.
    modified: i128,
    /// Inode/metadata change time (`st_ctime` / NT `ChangeTime`).
    changed: i128,
    /// `st_mode` on unix, `dwFileAttributes` on Windows.
    raw_mode: u32,
    /// True when the object redirects name resolution.
    ///
    /// On unix that is exactly "is a symbolic link". On Windows it is *any*
    /// `FILE_ATTRIBUTE_REPARSE_POINT`, which is strictly broader: a junction
    /// escapes a path just as effectively as a symlink and must never be
    /// traversed. Parent components are rejected on this predicate.
    indirect: bool,
}

impl TrackedMetadata {
    fn is_regular(self) -> bool {
        self.kind == TrackedEntryKind::Regular
    }
}

/// A tracked Git `120000` entry together with the way the host worktree stores
/// it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TrackedSymlink {
    /// The link target exactly as the host filesystem reports it.
    target: PathBuf,
    representation: SymlinkRepresentation,
}

/// How a symbolic link is physically represented in the host worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SymlinkRepresentation {
    /// A real filesystem symbolic link. `directory` selects `symlink_dir` over
    /// `symlink_file` when the link is recreated on Windows; it is meaningless
    /// on unix, where a single `symlink(2)` covers both.
    Native { directory: bool },
    /// A plain file whose bytes *are* the link target text.
    ///
    /// This is how Git-for-Windows checks a `120000` entry out when
    /// `core.symlinks=false`, which is its default because creating a symbolic
    /// link requires `SeCreateSymbolicLinkPrivilege` (Developer Mode). Git
    /// reads the same bytes back as the `120000` blob, so the representation
    /// round-trips through the generated repository unchanged.
    #[cfg(windows)]
    PlainFile,
}

enum OpenedTrackedPath {
    Missing,
    Directory(FileIdentity),
    Regular {
        file: File,
        metadata: TrackedMetadata,
    },
    Symlink(TrackedSymlink),
}

/// Build a bounded, self-contained shallow Git checkout from a host worktree.
///
/// The host path must be the root of a Git worktree. All stage-zero tracked
/// state is preserved, including staged versus unstaged bytes, modes, symlinks,
/// binary contents, and deletions. Unmerged indexes, special index flags,
/// uninitialized gitlinks, unsupported filesystem objects, and unsafe paths are
/// rejected rather than flattened or silently omitted.
///
/// Untracked and ignored paths are never copied. Hard-linked tracked files and
/// tracked special files are rejected because their external identity cannot
/// be reproduced safely. Source traversal is descriptor-relative, and the
/// function revalidates repository, index, and worktree identity before
/// returning. It does not mutate the source repository or copy source `.git`
/// data.
pub fn build_isolated_git_snapshot(
    host_workspace: impl AsRef<Path>,
) -> Result<IsolatedGitSnapshot> {
    build_isolated_git_snapshot_with_max_submodule_depth(host_workspace, MAX_SUBMODULE_DEPTH)
}

/// Build an isolated snapshot while rejecting submodules deeper than `max_depth`.
///
/// The superproject has depth zero and its direct submodules have depth one.
/// Consumers with a narrower carrier contract can therefore reject nested
/// repositories before inspecting or materializing them.
pub fn build_isolated_git_snapshot_with_max_submodule_depth(
    host_workspace: impl AsRef<Path>,
    max_depth: usize,
) -> Result<IsolatedGitSnapshot> {
    build_isolated_git_snapshot_impl(host_workspace.as_ref(), max_depth)
}

fn build_isolated_git_snapshot_impl(
    host_workspace: &Path,
    max_submodule_depth: usize,
) -> Result<IsolatedGitSnapshot> {
    let host_workspace = host_workspace
        .canonicalize()
        .with_context(|| format!("canonicalizing host workspace {}", host_workspace.display()))?;
    ensure_repository_root(&host_workspace)?;
    let host_root_identity = repository_root_identity(&host_workspace)?;

    let root = tempfile::Builder::new()
        .prefix("ah-test-in-vm-source-state-")
        .tempdir()
        .context("creating isolated source-state staging directory")?;
    let workspace_path = root.path().join("workspace");
    fs::create_dir(&workspace_path).context("creating generated superproject directory")?;
    let empty_template = root.path().join("empty-git-template");
    fs::create_dir(&empty_template).context("creating empty Git template directory")?;
    let pack_root = root.path().join("pack-scratch");
    fs::create_dir(&pack_root).context("creating pack scratch directory")?;
    let safe_fsmonitor_hook = root.path().join("safe-fsmonitor-hook");
    create_safe_fsmonitor_hook(&safe_fsmonitor_hook)?;

    let mut seen_repositories = HashSet::new();
    let mut repositories = Vec::new();
    materialize_repository(
        &host_workspace,
        Path::new(""),
        &workspace_path,
        &empty_template,
        &pack_root,
        &safe_fsmonitor_hook,
        BTreeSet::new(),
        0,
        max_submodule_depth,
        Some(host_root_identity),
        &mut seen_repositories,
        &mut repositories,
    )?;

    validate_recursive_submodules(&workspace_path)?;
    audit_generated_metadata(&workspace_path, &repositories)?;

    let stats = IsolatedGitSnapshotStats {
        format_version: SOURCE_SNAPSHOT_FORMAT_VERSION,
        repository_count: repositories.len(),
        tracked_entry_count: repositories.iter().map(|repo| repo.tracked_entry_count).sum(),
        materialized_entry_count: repositories
            .iter()
            .map(|repo| repo.materialized_entry_count)
            .sum(),
        git_metadata_bytes: repositories.iter().map(|repo| repo.git_metadata_bytes).sum(),
        pack_bytes: repositories.iter().map(|repo| repo.pack_bytes).sum(),
    };

    Ok(IsolatedGitSnapshot {
        root,
        workspace_path,
        stats,
        repositories,
    })
}

#[allow(clippy::too_many_arguments)]
fn materialize_repository(
    host_path: &Path,
    relative_path: &Path,
    generated_workspace: &Path,
    empty_template: &Path,
    pack_root: &Path,
    safe_fsmonitor_hook: &Path,
    mut required_commits: BTreeSet<String>,
    depth: usize,
    max_submodule_depth: usize,
    expected_root_identity: Option<FileIdentity>,
    seen_repositories: &mut HashSet<PathBuf>,
    repositories: &mut Vec<SnapshotRepositoryStats>,
) -> Result<()> {
    ensure!(
        depth <= max_submodule_depth,
        "submodule nesting exceeds the configured maximum depth of {max_submodule_depth}: {}",
        relative_path.display()
    );
    let host_path = host_path
        .canonicalize()
        .with_context(|| format!("canonicalizing repository {}", host_path.display()))?;
    ensure_repository_root(&host_path)?;
    if let Some(expected) = expected_root_identity {
        ensure!(
            repository_root_identity(&host_path)? == expected,
            "tracked submodule root changed before snapshotting {}",
            host_path.display()
        );
    }
    ensure!(
        seen_repositories.insert(host_path.clone()),
        "recursive or duplicate submodule repository detected at {}",
        host_path.display()
    );

    let source = inspect_repository(
        &host_path,
        relative_path,
        &mut required_commits,
        safe_fsmonitor_hook,
    )?;
    let generated_path = generated_workspace.join(relative_path);
    fs::create_dir_all(&generated_path).with_context(|| {
        format!(
            "creating generated repository directory {}",
            generated_path.display()
        )
    })?;

    initialize_generated_repository(&source, &generated_path, empty_template, pack_root)?;
    let materialized_entry_count = materialize_current_tracked_bytes(&source, &generated_path)?;

    let mut child_specs = Vec::new();
    for entry in source.entries.iter().filter(|entry| entry.is_gitlink()) {
        let child_host_path = source.host_path.join(&entry.path);
        let OpenedTrackedPath::Directory(child_identity) = open_tracked_path(&source, entry)?
        else {
            bail!(
                "tracked submodule {} is not an initialized real directory at {}",
                entry.path.display(),
                child_host_path.display()
            );
        };
        // A gitlink whose directory has no `.git` entry is a submodule that
        // was never initialized (or was deinitialized): Git leaves an empty
        // directory there. Without this check the recursion below asks Git
        // for the child's root, Git walks up to the SUPERPROJECT, and the
        // rejection reads "path must be the Git worktree root, not a nested
        // directory", which names neither the cause nor the remedy. Still a
        // rejection (see the function docs: uninitialized gitlinks are never
        // silently omitted), just an actionable one. This is a diagnosis
        // only; `ensure_repository_root` stays the authority on what counts
        // as a repository root.
        if fs::symlink_metadata(child_host_path.join(".git")).is_err() {
            bail!(
                "tracked submodule {} is not initialized (no .git in {}); run \
                 `git submodule update --init -- {}` in {}",
                entry.path.display(),
                child_host_path.display(),
                entry.path.display(),
                source.host_path.display()
            );
        }
        let child_relative_path = source.relative_path.join(&entry.path);
        validate_repo_relative_path(&child_relative_path).with_context(|| {
            format!(
                "validating recursive submodule path {}",
                child_relative_path.display()
            )
        })?;

        let mut child_required = BTreeSet::from([entry.oid.clone()]);
        for boundary_commit in &source.boundary_commits {
            if let Some(boundary_oid) =
                commit_gitlink_oid(&source.host_path, boundary_commit, &entry.path)?
            {
                child_required.insert(boundary_oid);
            }
        }
        child_specs.push((
            child_host_path,
            child_relative_path,
            child_required,
            child_identity,
        ));
    }

    for (child_host_path, child_relative_path, child_required, child_identity) in child_specs {
        materialize_repository(
            &child_host_path,
            &child_relative_path,
            generated_workspace,
            empty_template,
            pack_root,
            safe_fsmonitor_hook,
            child_required,
            depth + 1,
            max_submodule_depth,
            Some(child_identity),
            seen_repositories,
            repositories,
        )?;
    }

    assert_source_repository_unchanged(&source)?;
    assert_materialized_worktree_matches(&source, &generated_path)?;
    // Never validate against host `git status`/`git diff`: those worktree
    // conversion paths execute repository-local clean/process filters. The
    // descriptor-relative raw comparison above plus exact HEAD/index
    // revalidation is the security boundary future checks must preserve.
    validate_generated_repository(&source, &generated_path)?;

    let git_dir = generated_path.join(".git");
    let git_metadata_bytes = directory_size(&git_dir)?;
    let pack_bytes = directory_size(&git_dir.join("objects/pack"))?;
    repositories.push(SnapshotRepositoryStats {
        relative_path: relative_path.to_path_buf(),
        head_oid: source.head_oid,
        object_format: source.object_format,
        tracked_entry_count: source.entries.len(),
        materialized_entry_count,
        git_metadata_bytes,
        pack_bytes,
    });

    Ok(())
}

fn inspect_repository(
    host_path: &Path,
    relative_path: &Path,
    required_commits: &mut BTreeSet<String>,
    safe_fsmonitor_hook: &Path,
) -> Result<RepositorySource> {
    let root_identity = repository_root_identity(host_path)?;
    let object_format = git_stdout_text(host_path, &["rev-parse", "--show-object-format"])?;
    ensure!(
        matches!(object_format.as_str(), "sha1" | "sha256"),
        "unsupported Git object format {object_format:?} in {}",
        host_path.display()
    );
    let head_oid = git_stdout_text(host_path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    validate_oid(&head_oid, &object_format)?;
    required_commits.insert(head_oid.clone());

    let index_bytes = git_output(host_path, &["ls-files", "--stage", "-z"])?.stdout;
    let entries = parse_index_entries(&index_bytes, &object_format).with_context(|| {
        format!(
            "parsing index entries for repository {}",
            relative_path.display()
        )
    })?;
    validate_index_flags(host_path, &entries, safe_fsmonitor_hook)?;

    let core_filemode = git_config_bool(host_path, "core.filemode", true)?;
    let core_ignorecase = git_config_bool(host_path, "core.ignorecase", false)?;
    let core_symlinks = git_config_bool(host_path, "core.symlinks", true)?;
    ensure!(
        repository_root_identity(host_path)? == root_identity,
        "repository root changed while inspecting {}",
        host_path.display()
    );

    Ok(RepositorySource {
        host_path: host_path.to_path_buf(),
        relative_path: relative_path.to_path_buf(),
        head_oid,
        object_format,
        index_bytes,
        entries,
        boundary_commits: required_commits.clone(),
        core_filemode,
        core_ignorecase,
        core_symlinks,
        root_identity,
        safe_fsmonitor_hook: safe_fsmonitor_hook.to_path_buf(),
    })
}

fn initialize_generated_repository(
    source: &RepositorySource,
    generated_path: &Path,
    empty_template: &Path,
    pack_root: &Path,
) -> Result<()> {
    let mut init = sanitized_git_command();
    init.arg("init")
        .arg("--quiet")
        .arg(format!("--object-format={}", source.object_format))
        .arg(format!("--template={}", empty_template.display()))
        .arg(generated_path);
    run_checked(init, "initializing fresh generated Git repository")?;

    set_local_config(generated_path, "core.logAllRefUpdates", "false")?;
    set_local_config(
        generated_path,
        "core.filemode",
        if source.core_filemode {
            "true"
        } else {
            "false"
        },
    )?;
    set_local_config(
        generated_path,
        "core.ignorecase",
        if source.core_ignorecase {
            "true"
        } else {
            "false"
        },
    )?;
    set_local_config(
        generated_path,
        "core.symlinks",
        if source.core_symlinks {
            "true"
        } else {
            "false"
        },
    )?;
    if source.entries.iter().any(IndexEntry::is_gitlink) {
        // Git treats a present nested worktree as deinitialized unless its
        // project path is active. A pathspec avoids copying source URLs or
        // submodule names while enabling every gitlink declared by the
        // generated tracked `.gitmodules` file.
        set_local_config(generated_path, "submodule.active", ".")?;
    }

    let object_ids = collect_snapshot_object_ids(source)?;
    let pack_path = pack_root.join(format!(
        "repo-{}.pack",
        unique_pack_name(&source.relative_path)
    ));
    create_minimal_pack(&source.host_path, &object_ids, &pack_path)?;
    import_pack(generated_path, &pack_path)?;
    fs::remove_file(&pack_path)
        .with_context(|| format!("removing transient pack {}", pack_path.display()))?;

    // A detached HEAD carries the exact source commit without leaking a host
    // branch name or creating any generated refs/reflogs.
    git_output_os(
        generated_path,
        &[
            OsString::from("update-ref"),
            OsString::from("--no-deref"),
            OsString::from("HEAD"),
            source.head_oid.clone().into(),
        ],
        None,
    )?;

    let shallow_path = generated_path.join(".git/shallow");
    let mut shallow = File::create(&shallow_path)
        .with_context(|| format!("creating shallow boundary {}", shallow_path.display()))?;
    for oid in &source.boundary_commits {
        writeln!(shallow, "{oid}").context("writing shallow boundary")?;
    }
    shallow.sync_all().context("syncing shallow boundary")?;

    git_output(generated_path, &["read-tree", "--empty"])?;
    git_output_os(
        generated_path,
        &[
            OsString::from("update-index"),
            OsString::from("-z"),
            OsString::from("--index-info"),
        ],
        Some(&source.index_bytes),
    )?;

    Ok(())
}

fn collect_snapshot_object_ids(source: &RepositorySource) -> Result<BTreeSet<String>> {
    let mut object_ids = BTreeSet::new();
    let mut type_requests = Vec::new();
    for commit_oid in &source.boundary_commits {
        validate_oid(commit_oid, &source.object_format)?;
        type_requests.push(ObjectTypeRequest {
            oid: commit_oid.clone(),
            expected_type: "commit",
            description: format!("required shallow boundary {commit_oid}"),
        });
        object_ids.insert(commit_oid.clone());
        let tree_expr = format!("{commit_oid}^{{tree}}");
        let root_tree = git_stdout_text(&source.host_path, &["rev-parse", "--verify", &tree_expr])?;
        validate_oid(&root_tree, &source.object_format)?;
        type_requests.push(ObjectTypeRequest {
            oid: root_tree.clone(),
            expected_type: "tree",
            description: format!("root tree for shallow boundary {commit_oid}"),
        });
        object_ids.insert(root_tree);

        let tree_output = git_output_os(
            &source.host_path,
            &[
                OsString::from("ls-tree"),
                OsString::from("-r"),
                OsString::from("-t"),
                OsString::from("-z"),
                commit_oid.into(),
            ],
            None,
        )?;
        validate_nul_stream(&tree_output.stdout, "git ls-tree")?;
        for record in split_nul(&tree_output.stdout) {
            let entry = parse_tree_entry(record, &source.object_format)?;
            validate_repo_relative_path(&entry.path)?;
            if entry.mode != "160000" {
                let expected_type = object_type_for_mode(&entry.mode)?;
                type_requests.push(ObjectTypeRequest {
                    oid: entry.oid.clone(),
                    expected_type,
                    description: format!(
                        "tree object {} for {} at shallow boundary {commit_oid}",
                        entry.oid,
                        entry.path.display()
                    ),
                });
                object_ids.insert(entry.oid);
            }
        }
    }

    for entry in &source.entries {
        if entry.is_gitlink() {
            continue;
        }
        type_requests.push(ObjectTypeRequest {
            oid: entry.oid.clone(),
            expected_type: "blob",
            description: format!("index object {} for {}", entry.oid, entry.path.display()),
        });
        object_ids.insert(entry.oid.clone());
    }

    validate_object_types_batch(&source.host_path, &source.object_format, &type_requests)?;

    Ok(object_ids)
}

fn validate_object_types_batch(
    host_repo: &Path,
    object_format: &str,
    requests: &[ObjectTypeRequest],
) -> Result<()> {
    ensure!(
        !requests.is_empty(),
        "refusing to validate an empty source-object batch"
    );

    for request in requests {
        validate_oid(&request.oid, object_format).with_context(|| {
            format!(
                "validating object ID for {} in {}",
                request.description,
                host_repo.display()
            )
        })?;
    }
    let stdout_limit = batch_check_stdout_limit(requests)?;

    let mut command = git_command(host_repo);
    // Git documents that batch output preserves input order and uses
    // `<input> missing` for an unresolved object. Full OIDs make the line
    // protocol unambiguous without invoking a shell or revision parser.
    // https://git-scm.com/docs/git-cat-file#_batch_output
    command
        .arg("cat-file")
        .arg("--batch-check=%(objectname) %(objecttype)")
        .arg("--buffer")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let command_description = format!("{command:?}");

    #[cfg(test)]
    BATCH_CHECK_PROCESS_COUNT.with(|count| count.set(count.get() + 1));

    let mut child = command
        .spawn()
        .with_context(|| format!("starting source-object batch check {command_description}"))?;
    let Some(mut stdin) = child.stdin.take() else {
        terminate_child(&mut child);
        bail!("opening source-object batch-check stdin");
    };
    let Some(mut stdout) = child.stdout.take() else {
        terminate_child(&mut child);
        bail!("opening source-object batch-check stdout");
    };
    let Some(mut stderr) = child.stderr.take() else {
        terminate_child(&mut child);
        bail!("opening source-object batch-check stderr");
    };

    let (status, stdin_result, stdout_result, stderr_result) = std::thread::scope(|scope| {
        let stdin_thread = scope.spawn(move || -> io::Result<()> {
            for request in requests {
                stdin.write_all(request.oid.as_bytes())?;
                stdin.write_all(b"\n")?;
            }
            stdin.flush()
        });
        let stdout_thread =
            scope.spawn(move || read_to_end_bounded(&mut stdout, stdout_limit, "stdout"));
        let stderr_thread = scope
            .spawn(move || read_to_end_bounded(&mut stderr, BATCH_CHECK_STDERR_LIMIT, "stderr"));

        let status = child.wait();
        if status.is_err() {
            terminate_child(&mut child);
        }
        (
            status,
            stdin_thread.join(),
            stdout_thread.join(),
            stderr_thread.join(),
        )
    });

    let stdout = joined_pipe_result(stdout_result, "reading source-object batch-check stdout")?;
    let stderr = joined_pipe_result(stderr_result, "reading source-object batch-check stderr")?;
    let status = status
        .with_context(|| format!("waiting for source-object batch check {command_description}"))?;
    ensure!(
        status.success(),
        "source-object batch check failed ({command_description}): {}",
        String::from_utf8_lossy(&stderr)
    );
    joined_pipe_result(stdin_result, "writing source-object batch-check stdin")?;
    ensure!(
        stderr.is_empty(),
        "source-object batch check wrote unexpected stderr ({command_description}): {}",
        String::from_utf8_lossy(&stderr)
    );

    validate_batch_check_output(host_repo, requests, &stdout)
}

fn batch_check_stdout_limit(requests: &[ObjectTypeRequest]) -> Result<usize> {
    // The longest valid record is `<full oid> missing\n`. Git ignores the
    // custom format for missing objects, and every successful object type is
    // shorter than `missing`.
    requests.iter().try_fold(0usize, |total, request| {
        total
            .checked_add(request.oid.len() + b" missing\n".len())
            .context("source-object batch-check output bound overflow")
    })
}

fn read_to_end_bounded(
    reader: &mut impl Read,
    limit: usize,
    stream_name: &str,
) -> io::Result<Vec<u8>> {
    let mut retained = Vec::with_capacity(limit.min(8 * 1024));
    let mut total = 0usize;
    let mut buffer = [0u8; 8 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total = total.checked_add(read).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("source-object batch-check {stream_name} byte count overflow"),
            )
        })?;
        if retained.len() < limit {
            let retained_now = read.min(limit - retained.len());
            retained.extend_from_slice(&buffer[..retained_now]);
        }
    }
    if total > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "source-object batch-check {stream_name} exceeded {limit} bytes ({total} bytes read)"
            ),
        ));
    }
    Ok(retained)
}

fn joined_pipe_result<T>(result: std::thread::Result<io::Result<T>>, operation: &str) -> Result<T> {
    let result = result.map_err(|_| anyhow::anyhow!("{operation} worker panicked"))?;
    result.with_context(|| operation.to_string())
}

fn terminate_child(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn validate_batch_check_output(
    host_repo: &Path,
    requests: &[ObjectTypeRequest],
    stdout: &[u8],
) -> Result<()> {
    let stdout = stdout
        .strip_suffix(b"\n")
        .context("source-object batch-check output is not newline terminated")?;
    let record_count = stdout.iter().filter(|byte| **byte == b'\n').count() + 1;
    ensure!(
        record_count == requests.len(),
        "source-object batch check for {} returned {} records for {} requests",
        host_repo.display(),
        record_count,
        requests.len()
    );

    for (position, (request, record)) in
        requests.iter().zip(stdout.split(|byte| *byte == b'\n')).enumerate()
    {
        let record = std::str::from_utf8(record).with_context(|| {
            format!(
                "source-object batch-check record {} for {} is not UTF-8",
                position + 1,
                request.description
            )
        })?;
        let Some((returned_oid, returned_type)) = record.split_once(' ') else {
            bail!(
                "malformed source-object batch-check record {} for {}: {record:?}",
                position + 1,
                request.description
            );
        };
        ensure!(
            !returned_oid.is_empty() && !returned_type.is_empty() && !returned_type.contains(' '),
            "malformed source-object batch-check record {} for {}: {record:?}",
            position + 1,
            request.description
        );
        ensure!(
            returned_oid == request.oid,
            "source-object batch-check record {} for {} returned object ID {:?}, expected {}",
            position + 1,
            request.description,
            returned_oid,
            request.oid
        );
        ensure!(
            returned_type != "missing",
            "{} is missing from {}",
            request.description,
            host_repo.display()
        );
        ensure!(
            matches!(returned_type, "blob" | "tree" | "commit" | "tag"),
            "{} in {} has unexpected object type {:?}",
            request.description,
            host_repo.display(),
            returned_type
        );
        ensure!(
            returned_type == request.expected_type,
            "{} in {} is {}, not a {}",
            request.description,
            host_repo.display(),
            returned_type,
            request.expected_type
        );
    }
    Ok(())
}

fn create_minimal_pack(host_repo: &Path, object_ids: &BTreeSet<String>, path: &Path) -> Result<()> {
    ensure!(
        !object_ids.is_empty(),
        "refusing to create an empty source-state pack"
    );
    let pack_file = File::create(path)
        .with_context(|| format!("creating source-state pack {}", path.display()))?;
    let mut command = git_command(host_repo);
    command
        .args([
            "pack-objects",
            "--stdout",
            "--compression=9",
            "--delta-base-offset",
            // Reusing the host's packed representation would make the
            // snapshot depend on whether an object happens to be loose or on
            // the host's previous repack choices.
            "--no-reuse-delta",
            "--no-reuse-object",
            "--threads=1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::from(pack_file))
        .stderr(Stdio::piped());
    let mut child = command.spawn().context("starting Git pack-objects")?;
    {
        let mut stdin = child.stdin.take().context("opening pack-objects stdin")?;
        for oid in object_ids {
            writeln!(stdin, "{oid}").context("writing object id to pack-objects")?;
        }
    }
    let output = child.reliable_wait_with_output().context("waiting for Git pack-objects")?;
    ensure!(
        output.status.success(),
        "Git pack-objects failed for {}: {}",
        host_repo.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn import_pack(generated_repo: &Path, pack_path: &Path) -> Result<()> {
    let pack_file = File::open(pack_path)
        .with_context(|| format!("opening generated pack {}", pack_path.display()))?;
    let mut command = git_command(generated_repo);
    command.args(["index-pack", "--stdin"]).stdin(Stdio::from(pack_file));
    run_checked(command, "importing minimal source-state pack")?;
    Ok(())
}

fn materialize_current_tracked_bytes(
    source: &RepositorySource,
    generated_path: &Path,
) -> Result<usize> {
    let mut materialized = 0;
    for entry in source.entries.iter().filter(|entry| !entry.is_gitlink()) {
        validate_repo_relative_path(&entry.path)?;
        let destination = generated_path.join(&entry.path);
        match open_tracked_path(source, entry)? {
            OpenedTrackedPath::Missing | OpenedTrackedPath::Directory(_) => continue,
            OpenedTrackedPath::Symlink(link) => {
                create_tracked_parent(&destination)?;
                materialize_tracked_symlink(&destination, &link)?;
            }
            OpenedTrackedPath::Regular { file, metadata } => {
                create_tracked_parent(&destination)?;
                copy_open_regular_file(file, &destination, &metadata, &entry.mode).with_context(
                    || {
                        format!(
                            "copying tracked source file {}",
                            source.host_path.join(&entry.path).display()
                        )
                    },
                )?;
            }
        }
        materialized += 1;
    }
    Ok(materialized)
}

fn create_tracked_parent(destination: &Path) -> Result<()> {
    let parent = destination.parent().context("tracked path has no parent")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("creating tracked destination parent {}", parent.display()))
}

/// Recreate a tracked symbolic link inside the generated checkout.
///
/// The unix arm is a plain `symlink(2)`. The Windows arm reproduces whichever
/// representation the host worktree used, because the generated repository
/// inherits the source's `core.symlinks` setting and Git only agrees with one
/// of them.
#[cfg(unix)]
fn materialize_tracked_symlink(destination: &Path, link: &TrackedSymlink) -> Result<()> {
    symlink(&link.target, destination).with_context(|| {
        format!(
            "creating tracked symlink {} -> {}",
            destination.display(),
            link.target.display()
        )
    })
}

#[cfg(windows)]
fn materialize_tracked_symlink(destination: &Path, link: &TrackedSymlink) -> Result<()> {
    match link.representation {
        SymlinkRepresentation::PlainFile => {
            // Byte-for-byte what Git itself writes for a `120000` entry when
            // `core.symlinks=false`, so Git reads these bytes straight back as
            // the link blob and the generated worktree stays clean.
            fs::write(destination, os_str_bytes(link.target.as_os_str())).with_context(|| {
                format!(
                    "writing tracked symlink {} as its core.symlinks=false representation",
                    destination.display()
                )
            })
        }
        SymlinkRepresentation::Native { directory } => {
            let created = if directory {
                std::os::windows::fs::symlink_dir(&link.target, destination)
            } else {
                std::os::windows::fs::symlink_file(&link.target, destination)
            };
            created.with_context(|| {
                format!(
                    "creating tracked symlink {} -> {} (creating a symbolic link on Windows \
                     requires Developer Mode or SeCreateSymbolicLinkPrivilege)",
                    destination.display(),
                    link.target.display()
                )
            })
        }
    }
}

fn copy_open_regular_file(
    mut input: File,
    destination: &Path,
    expected_metadata: &TrackedMetadata,
    indexed_mode: &str,
) -> Result<()> {
    ensure!(
        expected_metadata.is_regular() && expected_metadata.link_count == 1,
        "tracked source is not an isolated regular file"
    );
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .with_context(|| format!("creating tracked snapshot file {}", destination.display()))?;
    std::io::copy(&mut input, &mut output)
        .with_context(|| format!("copying tracked file into {}", destination.display()))?;
    output
        .sync_all()
        .with_context(|| format!("syncing tracked snapshot file {}", destination.display()))?;
    let final_metadata =
        file_metadata(&input).context("reading tracked source metadata after copying")?;
    ensure!(
        stable_file_metadata(expected_metadata, &final_metadata),
        "tracked source changed while snapshotting"
    );
    apply_tracked_file_mode(destination, &final_metadata, indexed_mode)
}

/// Reproduce the tracked file's executable mode in the generated checkout.
///
/// On unix the bit is read from the *worktree*, which is what Git itself does
/// when `core.filemode=true`: an unstaged `chmod +x` is genuine source state
/// and must travel alongside unstaged content.
///
/// On Windows there is no bit to read. NTFS has none, and Git-for-Windows
/// writes `core.filemode=false` at `git init` — `inspect_repository` reads that
/// setting and `initialize_generated_repository` copies it, so the generated
/// repository is self-consistent and never consults the missing bit. The index
/// mode is the only surviving statement about executability, and it reaches the
/// guest through the byte-identical replayed index that
/// `validate_generated_repository` compares against the source.
///
/// Documented narrowing: an executable-mode change that was never staged is
/// unobservable on a Windows host and therefore does not travel. This is not a
/// weakened security check — no content can be smuggled by it — and it is
/// exactly what Git itself does with `core.filemode=false`.
#[cfg(unix)]
fn apply_tracked_file_mode(
    destination: &Path,
    metadata: &TrackedMetadata,
    _indexed_mode: &str,
) -> Result<()> {
    let executable = metadata.raw_mode & 0o111 != 0;
    fs::set_permissions(
        destination,
        fs::Permissions::from_mode(if executable { 0o755 } else { 0o644 }),
    )
    .with_context(|| format!("setting tracked file mode {}", destination.display()))
}

#[cfg(not(unix))]
fn apply_tracked_file_mode(
    _destination: &Path,
    _metadata: &TrackedMetadata,
    indexed_mode: &str,
) -> Result<()> {
    ensure!(
        matches!(indexed_mode, "100644" | "100755" | "120000"),
        "tracked regular file has index mode {indexed_mode}, which no generated \
         worktree entry can represent"
    );
    Ok(())
}

/// True when two metadata readings of the same open handle describe an
/// unchanged, isolated regular file.
///
/// Every field the platform exposes is compared, so a concurrent truncate,
/// rewrite, relink or mode change between the two readings is rejected.
fn stable_file_metadata(before: &TrackedMetadata, after: &TrackedMetadata) -> bool {
    before == after && before.is_regular() && before.link_count == 1
}

fn assert_materialized_worktree_matches(
    source: &RepositorySource,
    generated_path: &Path,
) -> Result<()> {
    for entry in source.entries.iter().filter(|entry| !entry.is_gitlink()) {
        let destination = generated_path.join(&entry.path);
        match open_tracked_path(source, entry)? {
            OpenedTrackedPath::Missing | OpenedTrackedPath::Directory(_) => ensure!(
                fs::symlink_metadata(&destination).is_err(),
                "tracked deletion was materialized in generated repository: {}",
                entry.path.display()
            ),
            OpenedTrackedPath::Symlink(link) => {
                assert_materialized_symlink_matches(&destination, &link, &entry.path)?;
            }
            OpenedTrackedPath::Regular { mut file, metadata } => {
                let generated_metadata = fs::symlink_metadata(&destination).with_context(|| {
                    format!("reading generated tracked file {}", destination.display())
                })?;
                ensure!(
                    generated_metadata.is_file() && !generated_metadata.file_type().is_symlink(),
                    "generated tracked path changed type: {}",
                    entry.path.display()
                );
                assert_tracked_executable_mode_matches(
                    &metadata,
                    &generated_metadata,
                    &entry.mode,
                    &entry.path,
                )?;
                let mut generated_file = File::open(&destination).with_context(|| {
                    format!("opening generated tracked file {}", destination.display())
                })?;
                ensure!(
                    streams_equal(&mut file, &mut generated_file)?,
                    "tracked file bytes changed while snapshotting {}",
                    entry.path.display()
                );
            }
        }
    }
    Ok(())
}

/// Verify that the generated checkout reproduced a tracked symbolic link.
#[cfg(unix)]
fn assert_materialized_symlink_matches(
    destination: &Path,
    link: &TrackedSymlink,
    relative_path: &Path,
) -> Result<()> {
    let generated_target = fs::read_link(destination).with_context(|| {
        format!(
            "reading generated tracked symlink {}",
            destination.display()
        )
    })?;
    ensure!(
        generated_target == link.target,
        "tracked symlink target changed while snapshotting {}",
        relative_path.display()
    );
    Ok(())
}

#[cfg(windows)]
fn assert_materialized_symlink_matches(
    destination: &Path,
    link: &TrackedSymlink,
    relative_path: &Path,
) -> Result<()> {
    match link.representation {
        SymlinkRepresentation::PlainFile => {
            let generated_metadata = fs::symlink_metadata(destination).with_context(|| {
                format!(
                    "reading generated tracked symlink representation {}",
                    destination.display()
                )
            })?;
            ensure!(
                generated_metadata.is_file() && !generated_metadata.file_type().is_symlink(),
                "generated tracked symlink changed type: {}",
                relative_path.display()
            );
            let generated_target = fs::read(destination).with_context(|| {
                format!(
                    "reading generated tracked symlink target {}",
                    destination.display()
                )
            })?;
            ensure!(
                generated_target == os_str_bytes(link.target.as_os_str()),
                "tracked symlink target changed while snapshotting {}",
                relative_path.display()
            );
        }
        SymlinkRepresentation::Native { .. } => {
            let generated_target = fs::read_link(destination).with_context(|| {
                format!(
                    "reading generated tracked symlink {}",
                    destination.display()
                )
            })?;
            ensure!(
                generated_target == link.target,
                "tracked symlink target changed while snapshotting {}",
                relative_path.display()
            );
        }
    }
    Ok(())
}

/// Verify that the generated checkout reproduced a tracked file's executable
/// mode. See [`apply_tracked_file_mode`] for why the two platforms consult
/// different sources of truth.
#[cfg(unix)]
fn assert_tracked_executable_mode_matches(
    source_metadata: &TrackedMetadata,
    generated_metadata: &fs::Metadata,
    _indexed_mode: &str,
    relative_path: &Path,
) -> Result<()> {
    ensure!(
        (source_metadata.raw_mode & 0o111 != 0)
            == (generated_metadata.permissions().mode() & 0o111 != 0),
        "tracked executable mode changed while snapshotting {}",
        relative_path.display()
    );
    Ok(())
}

#[cfg(not(unix))]
fn assert_tracked_executable_mode_matches(
    _source_metadata: &TrackedMetadata,
    _generated_metadata: &fs::Metadata,
    indexed_mode: &str,
    relative_path: &Path,
) -> Result<()> {
    // There is no worktree bit on either side to compare. What travels is the
    // index mode, and `validate_generated_repository` already asserts the
    // generated index is byte-identical to the captured source index, so the
    // remaining obligation here is that the mode is one the carrier can carry.
    ensure!(
        matches!(indexed_mode, "100644" | "100755" | "120000"),
        "tracked path {} has index mode {indexed_mode}, which no generated worktree \
         entry can represent",
        relative_path.display()
    );
    Ok(())
}

fn streams_equal(left: &mut File, right: &mut File) -> Result<bool> {
    let mut left_buffer = [0_u8; 64 * 1024];
    let mut right_buffer = [0_u8; 64 * 1024];
    loop {
        let left_len = left.read(&mut left_buffer).context("reading source stream")?;
        let right_len = right.read(&mut right_buffer).context("reading generated stream")?;
        if left_len != right_len || left_buffer[..left_len] != right_buffer[..right_len] {
            return Ok(false);
        }
        if left_len == 0 {
            return Ok(true);
        }
    }
}

/// Open one tracked index entry in the host worktree, descriptor-relatively.
///
/// The repository root is opened once by full path without following a final
/// symlink; every component below it is opened relative to the previously
/// opened directory *handle*, never by name. Each hop re-verifies that the
/// handle it just obtained has the identity the preceding metadata read
/// reported, so a component swapped between the two operations is rejected
/// rather than followed.
///
/// This function is shared verbatim by both platforms; only the primitives
/// below it are `cfg`-selected. See `winat.rs` for the Windows mapping.
fn open_tracked_path(source: &RepositorySource, entry: &IndexEntry) -> Result<OpenedTrackedPath> {
    let relative_path = entry.path.as_path();
    validate_repo_relative_path(relative_path)?;
    let root = open_directory_without_following(&source.host_path).with_context(|| {
        format!(
            "opening repository root without following symlinks {}",
            source.host_path.display()
        )
    })?;
    ensure!(
        file_metadata(&root).context("reading opened repository root")?.identity
            == source.root_identity,
        "repository root changed while snapshotting {}",
        source.host_path.display()
    );

    let components = relative_path.components().collect::<Vec<_>>();
    let mut parent = root;
    for component in &components[..components.len() - 1] {
        let Component::Normal(name) = component else {
            bail!(
                "unsafe tracked path component in {}",
                relative_path.display()
            );
        };
        let Some(metadata) = metadata_at(&parent, name)? else {
            return Ok(OpenedTrackedPath::Missing);
        };
        // Any indirection in a parent component is a path-escape vector, which
        // is exactly what `O_NOFOLLOW` / `FILE_OPEN_REPARSE_POINT` closes. On
        // Windows this rejects junctions too, not only symbolic links.
        if metadata.indirect {
            bail!(
                "tracked source parent is a symlink or reparse point: {}",
                relative_path.display()
            );
        }
        if metadata.kind != TrackedEntryKind::Directory {
            return Ok(OpenedTrackedPath::Missing);
        }
        let next = open_directory_at(&parent, name).with_context(|| {
            format!(
                "opening tracked source parent without following symlinks {}",
                relative_path.display()
            )
        })?;
        ensure!(
            file_metadata(&next).context("reading tracked parent metadata")?.identity
                == metadata.identity,
            "tracked source parent changed while snapshotting {}",
            relative_path.display()
        );
        parent = next;
    }

    let Component::Normal(name) = components.last().context("tracked path has no basename")? else {
        bail!(
            "unsafe tracked path component in {}",
            relative_path.display()
        );
    };
    let Some(metadata) = metadata_at(&parent, name)? else {
        return Ok(OpenedTrackedPath::Missing);
    };
    match metadata.kind {
        TrackedEntryKind::Directory => {
            return Ok(OpenedTrackedPath::Directory(metadata.identity));
        }
        TrackedEntryKind::Symlink => {
            let (target, directory) = read_link_at(&parent, name)?;
            let after = metadata_at(&parent, name)?.context("tracked symlink disappeared")?;
            ensure!(
                after.kind == TrackedEntryKind::Symlink && metadata.identity == after.identity,
                "tracked symlink changed while snapshotting {}",
                relative_path.display()
            );
            return Ok(OpenedTrackedPath::Symlink(TrackedSymlink {
                target,
                representation: SymlinkRepresentation::Native { directory },
            }));
        }
        TrackedEntryKind::Regular => {}
        TrackedEntryKind::Unsupported => bail!(
            "tracked path {} has unsupported filesystem type",
            source.host_path.join(relative_path).display()
        ),
    }
    ensure!(
        metadata.link_count == 1,
        "tracked source is hard-linked and cannot be isolated safely: {}",
        source.host_path.join(relative_path).display()
    );
    let mut file = open_regular_at(&parent, name).with_context(|| {
        format!(
            "opening tracked file without symlink traversal {}",
            source.host_path.join(relative_path).display()
        )
    })?;
    let opened_metadata = file_metadata(&file).context("reading opened tracked file metadata")?;
    ensure!(
        opened_metadata.is_regular()
            && opened_metadata.identity == metadata.identity
            && opened_metadata.link_count == 1,
        "tracked source changed type or identity while snapshotting: {}",
        source.host_path.join(relative_path).display()
    );
    if let Some(link) = symlink_stored_as_plain_file(source, entry, &mut file)? {
        ensure!(
            stable_file_metadata(
                &opened_metadata,
                &file_metadata(&file).context("re-reading tracked symlink representation")?
            ),
            "tracked symlink changed while snapshotting {}",
            relative_path.display()
        );
        return Ok(OpenedTrackedPath::Symlink(link));
    }
    Ok(OpenedTrackedPath::Regular {
        file,
        metadata: opened_metadata,
    })
}

/// Recognize a `120000` index entry that the host worktree stores as a plain
/// file rather than as a real symbolic link.
///
/// On unix the worktree type is authoritative and this never fires: a plain
/// file at a `120000` path is a genuine typechange and is carried as a regular
/// file, exactly as it was before this crate was ported.
#[cfg(unix)]
fn symlink_stored_as_plain_file(
    _source: &RepositorySource,
    _entry: &IndexEntry,
    _file: &mut File,
) -> Result<Option<TrackedSymlink>> {
    Ok(None)
}

/// On Windows the worktree type cannot be authoritative. Git-for-Windows sets
/// `core.symlinks=false` at `git init` unless the process holds
/// `SeCreateSymbolicLinkPrivilege`, and with that setting it checks a `120000`
/// index entry out as a *plain file whose bytes are the target text*. Deciding
/// from the filesystem type alone would therefore turn every tracked symbolic
/// link into a `100644` regular file on the way to the guest — a silent
/// typechange in the Linux guest, and a Layer-3 cache key that partitions per
/// host for the same repository.
///
/// The index mode is consulted first, and only when the repository itself says
/// symbolic links are not representable. A repository with
/// `core.symlinks=true` whose worktree holds a plain file at a `120000` path is
/// a real typechange and still reaches the regular-file path, matching unix.
#[cfg(windows)]
fn symlink_stored_as_plain_file(
    source: &RepositorySource,
    entry: &IndexEntry,
    file: &mut File,
) -> Result<Option<TrackedSymlink>> {
    if entry.mode != "120000" || source.core_symlinks {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(MAX_SYMLINK_TARGET_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| {
            format!(
                "reading tracked symlink representation {}",
                source.host_path.join(&entry.path).display()
            )
        })?;
    ensure!(
        bytes.len() <= MAX_SYMLINK_TARGET_BYTES,
        "tracked symlink target exceeds {MAX_SYMLINK_TARGET_BYTES} bytes: {}",
        entry.path.display()
    );
    ensure!(
        !bytes.is_empty(),
        "tracked symlink target is empty: {}",
        entry.path.display()
    );
    // `bytes_to_path` rejects an embedded NUL and, on Windows, non-UTF-8.
    let target = bytes_to_path(&bytes).with_context(|| {
        format!(
            "decoding tracked symlink target for {}",
            entry.path.display()
        )
    })?;
    Ok(Some(TrackedSymlink {
        target,
        representation: SymlinkRepresentation::PlainFile,
    }))
}

#[cfg(unix)]
fn open_directory_without_following(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC);
    options.open(path)
}

#[cfg(windows)]
fn open_directory_without_following(path: &Path) -> std::io::Result<File> {
    winat::open_directory_without_following(path)
}

#[cfg(unix)]
fn open_directory_at(parent: &File, name: &OsStr) -> std::io::Result<File> {
    open_at(
        parent,
        name,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
    )
}

#[cfg(windows)]
fn open_directory_at(parent: &File, name: &OsStr) -> std::io::Result<File> {
    winat::open_directory_at(parent, name)
}

#[cfg(unix)]
fn open_regular_at(parent: &File, name: &OsStr) -> std::io::Result<File> {
    open_at(
        parent,
        name,
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
    )
}

#[cfg(windows)]
fn open_regular_at(parent: &File, name: &OsStr) -> std::io::Result<File> {
    winat::open_regular_at(parent, name)
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn open_at(parent: &File, name: &OsStr, flags: libc::c_int) -> std::io::Result<File> {
    let name = c_path_component(name)?;
    // SAFETY: `name` is NUL-terminated, `parent` remains open for the call, and
    // a successful descriptor is immediately owned by `File`.
    let descriptor = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if descriptor < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `openat` returned a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn metadata_at(parent: &File, name: &OsStr) -> Result<Option<TrackedMetadata>> {
    let name = c_path_component(name)?;
    // SAFETY: a zeroed `stat` is a valid output buffer and all pointers remain
    // live for the duration of `fstatat`.
    let mut metadata = unsafe { std::mem::zeroed::<libc::stat>() };
    // SAFETY: `parent` and `name` are valid, and the output points to `metadata`.
    let result = unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            &mut metadata,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result == 0 {
        return Ok(Some(tracked_metadata_from_stat(&metadata)));
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::NotFound {
        Ok(None)
    } else {
        Err(error).context("reading tracked path metadata without following symlinks")
    }
}

#[cfg(windows)]
fn metadata_at(parent: &File, name: &OsStr) -> Result<Option<TrackedMetadata>> {
    Ok(winat::metadata_at(parent, name)
        .context("reading tracked path metadata without following symlinks")?
        .map(tracked_metadata_from_raw))
}

/// Read the metadata of an already open handle: the `fstat(2)` analogue.
#[cfg(unix)]
fn file_metadata(file: &File) -> Result<TrackedMetadata> {
    let metadata = file.metadata().context("reading open file metadata")?;
    Ok(tracked_metadata_from_fs(&metadata))
}

#[cfg(windows)]
fn file_metadata(file: &File) -> Result<TrackedMetadata> {
    Ok(tracked_metadata_from_raw(
        winat::file_metadata(file).context("reading open file metadata")?,
    ))
}

#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
fn tracked_metadata_from_stat(metadata: &libc::stat) -> TrackedMetadata {
    let mode = metadata.st_mode as u32;
    TrackedMetadata {
        kind: unix_entry_kind(mode),
        identity: FileIdentity {
            device: metadata.st_dev as u64,
            inode: metadata.st_ino as u128,
        },
        link_count: metadata.st_nlink as u64,
        length: metadata.st_size as u64,
        modified: i128::from(metadata.st_mtime as i64) * 1_000_000_000
            + i128::from(metadata.st_mtime_nsec as i64),
        changed: i128::from(metadata.st_ctime as i64) * 1_000_000_000
            + i128::from(metadata.st_ctime_nsec as i64),
        raw_mode: mode,
        indirect: unix_entry_kind(mode) == TrackedEntryKind::Symlink,
    }
}

#[cfg(unix)]
fn tracked_metadata_from_fs(metadata: &fs::Metadata) -> TrackedMetadata {
    let mode = metadata.mode();
    TrackedMetadata {
        kind: unix_entry_kind(mode),
        identity: FileIdentity {
            device: metadata.dev(),
            inode: u128::from(metadata.ino()),
        },
        link_count: metadata.nlink(),
        length: metadata.len(),
        modified: i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec()),
        changed: i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec()),
        raw_mode: mode,
        indirect: unix_entry_kind(mode) == TrackedEntryKind::Symlink,
    }
}

#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
fn unix_entry_kind(mode: u32) -> TrackedEntryKind {
    match mode & libc::S_IFMT as u32 {
        format if format == libc::S_IFDIR as u32 => TrackedEntryKind::Directory,
        format if format == libc::S_IFREG as u32 => TrackedEntryKind::Regular,
        format if format == libc::S_IFLNK as u32 => TrackedEntryKind::Symlink,
        // FIFOs, sockets, block and character devices. A FIFO in particular is
        // why `open_regular_at` passes `O_NONBLOCK`: reaching this rejection
        // must not be able to block the snapshot.
        _ => TrackedEntryKind::Unsupported,
    }
}

#[cfg(windows)]
fn tracked_metadata_from_raw(raw: winat::RawFileMetadata) -> TrackedMetadata {
    let kind = if raw.has_reparse_point() {
        if raw.is_symlink() {
            TrackedEntryKind::Symlink
        } else {
            // Junctions, OneDrive placeholders, AppExecLinks, deduplication
            // stubs and every future tag. None is representable in a Git tree
            // and none may be traversed, so all of them fail closed. A
            // directory symlink is *not* here: it carries
            // `IO_REPARSE_TAG_SYMLINK` and is classified above, before the
            // directory attribute is even consulted.
            TrackedEntryKind::Unsupported
        }
    } else if raw.is_directory_attribute() {
        TrackedEntryKind::Directory
    } else {
        TrackedEntryKind::Regular
    };
    TrackedMetadata {
        kind,
        identity: FileIdentity {
            device: u64::from(raw.volume_serial_number),
            inode: u128::from(raw.file_id as u64),
        },
        link_count: u64::from(raw.number_of_links),
        length: raw.end_of_file.max(0) as u64,
        modified: i128::from(raw.last_write_time),
        changed: i128::from(raw.change_time),
        raw_mode: raw.file_attributes,
        indirect: raw.has_reparse_point(),
    }
}

/// Read a symbolic link relative to an open directory handle.
///
/// The boolean reports whether the link designates a directory, which only
/// Windows needs (`symlink_dir` versus `symlink_file`); unix always reports
/// `false` because `symlink(2)` makes no such distinction.
#[cfg(unix)]
#[allow(unsafe_code)]
fn read_link_at(parent: &File, name: &OsStr) -> Result<(PathBuf, bool)> {
    let name = c_path_component(name)?;
    let mut capacity = 256_usize;
    loop {
        ensure!(
            capacity <= MAX_SYMLINK_TARGET_BYTES,
            "tracked symlink target exceeds {MAX_SYMLINK_TARGET_BYTES} bytes"
        );
        let mut buffer = vec![0_u8; capacity];
        // SAFETY: the destination buffer is writable for `capacity` bytes and
        // `readlinkat` does not append a terminator.
        let length = unsafe {
            libc::readlinkat(
                parent.as_raw_fd(),
                name.as_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        if length < 0 {
            return Err(std::io::Error::last_os_error()).context("reading tracked symlink target");
        }
        let length = usize::try_from(length).context("negative symlink target length")?;
        if length < buffer.len() {
            buffer.truncate(length);
            return Ok((PathBuf::from(OsString::from_vec(buffer)), false));
        }
        capacity = capacity.checked_mul(2).context("tracked symlink target size overflow")?;
    }
}

#[cfg(windows)]
fn read_link_at(parent: &File, name: &OsStr) -> Result<(PathBuf, bool)> {
    let (target, directory) =
        winat::read_link_at(parent, name).context("reading tracked symlink target")?;
    ensure!(
        os_str_bytes(target.as_os_str()).len() <= MAX_SYMLINK_TARGET_BYTES,
        "tracked symlink target exceeds {MAX_SYMLINK_TARGET_BYTES} bytes"
    );
    Ok((target, directory))
}

#[cfg(unix)]
fn c_path_component(name: &OsStr) -> std::io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "filesystem path component contains NUL",
        )
    })
}

fn repository_root_identity(path: &Path) -> Result<FileIdentity> {
    let root = open_directory_without_following(path)
        .with_context(|| format!("opening repository root {}", path.display()))?;
    Ok(file_metadata(&root)
        .with_context(|| format!("reading repository root {}", path.display()))?
        .identity)
}

fn validate_generated_repository(source: &RepositorySource, generated_path: &Path) -> Result<()> {
    let generated_head = git_stdout_text(generated_path, &["rev-parse", "--verify", "HEAD"])?;
    ensure!(
        generated_head == source.head_oid,
        "generated HEAD mismatch for {}: expected {}, got {}",
        source.relative_path.display(),
        source.head_oid,
        generated_head
    );
    let is_shallow = git_stdout_text(generated_path, &["rev-parse", "--is-shallow-repository"])?;
    ensure!(
        is_shallow == "true",
        "generated repository is not shallow: {}",
        source.relative_path.display()
    );
    git_output(generated_path, &["log", "-1", "--format=%H"])?;
    let generated_index = git_output(generated_path, &["ls-files", "--stage", "-z"])?.stdout;
    ensure!(
        generated_index == source.index_bytes,
        "generated index differs from captured index for {}",
        source.relative_path.display()
    );
    let generated_resolve_undo =
        git_output(generated_path, &["ls-files", "--resolve-undo", "-z"])?.stdout;
    validate_nul_stream(&generated_resolve_undo, "git ls-files --resolve-undo")?;
    ensure!(
        generated_resolve_undo.is_empty(),
        "generated repository retained resolve-undo index state for {}",
        source.relative_path.display()
    );
    git_output(generated_path, &["fsck", "--full", "--no-reflogs"])?;
    Ok(())
}

fn assert_source_repository_unchanged(source: &RepositorySource) -> Result<()> {
    ensure!(
        repository_root_identity(&source.host_path)? == source.root_identity,
        "repository root changed while snapshotting {}",
        source.host_path.display()
    );
    ensure!(
        git_stdout_text(&source.host_path, &["rev-parse", "--show-object-format"])?
            == source.object_format,
        "repository object format changed while snapshotting {}",
        source.host_path.display()
    );
    ensure!(
        git_stdout_text(
            &source.host_path,
            &["rev-parse", "--verify", "HEAD^{commit}"]
        )? == source.head_oid,
        "repository HEAD changed while snapshotting {}",
        source.host_path.display()
    );
    let current_index = git_output(&source.host_path, &["ls-files", "--stage", "-z"])?.stdout;
    ensure!(
        current_index == source.index_bytes,
        "repository index changed while snapshotting {}",
        source.host_path.display()
    );
    validate_index_flags(
        &source.host_path,
        &source.entries,
        &source.safe_fsmonitor_hook,
    )?;
    Ok(())
}

fn validate_recursive_submodules(workspace: &Path) -> Result<()> {
    let output = git_output(
        workspace,
        &[
            "-c",
            "protocol.file.allow=never",
            "submodule",
            "status",
            "--recursive",
        ],
    )?;
    for line in output.stdout.split(|byte| *byte == b'\n').filter(|line| !line.is_empty()) {
        ensure!(
            !matches!(line.first(), Some(b'-') | Some(b'U')),
            "generated submodule is uninitialized or conflicted: {}",
            String::from_utf8_lossy(line)
        );
    }
    Ok(())
}

/// Local config keys a freshly generated snapshot repository is allowed to carry.
///
/// The generated repository is built by `git init` (see
/// `initialize_generated_repository`) followed by a handful of explicit
/// `set_local_config` calls. Everything in this list is therefore either
/// written deliberately by this module or emitted by `git init` itself; any
/// other key means host configuration leaked into the snapshot, which is what
/// `audit_generated_metadata` exists to catch.
///
/// Two groups deserve care because they are *conditional* — git writes them
/// only on some platforms / for some repository formats, so a naive allowlist
/// built by observing one host silently breaks on another:
///
/// * **Filesystem probes.** `git init` probes the work tree and records what it
///   found: `core.symlinks=false` where symlinks are unusable (Windows without
///   developer mode, FAT), `core.ignorecase=true` on case-insensitive
///   filesystems (APFS/HFS+, NTFS), and `core.precomposeunicode=true` on macOS,
///   where the kernel hands back NFD-decomposed path names and git must
///   re-compose them. See
///   <https://git-scm.com/docs/git-config#Documentation/git-config.txt-coreprecomposeUnicode>
///   and <https://git-scm.com/docs/git-config#Documentation/git-config.txt-coreignoreCase>.
///   `core.precomposeunicode` was the sibling missed when this list was first
///   written, and it made this audit fail on macOS and nowhere else.
/// * **Repository-format extensions.** `git init` records the selected object
///   format (`extensions.objectformat`, written for SHA-256 repositories) and
///   the selected ref storage backend (`extensions.refstorage`, written when
///   the reftable backend is chosen — git 2.45+). Both are properties of the
///   repository format git just created, not host state; global and system
///   config are already neutralised by `sanitized_git_command`, so neither
///   can carry a host preference into the snapshot.
///
/// Keep this in sync with git's `create_default_files()` /
/// `initialize_repository_version()` in `setup.c`. Verify against a live
/// `git init` on the platform in question rather than by reading:
/// `git init d && git -C d config --local --name-only --list`.
///
/// Deliberately NOT `#[cfg(unix)]`, per the module header: the regression test
/// that compares this list against a live `git init` must run on every platform
/// — that is the whole point of the list being platform-conditional.
fn is_permitted_generated_config_key(lowercase_key: &str) -> bool {
    matches!(
        lowercase_key,
        // Written by `git init` on every platform.
        "core.repositoryformatversion"
            | "core.bare"
            // Written by `git init`, then overwritten deliberately by
            // `initialize_generated_repository`.
            | "core.filemode"
            | "core.logallrefupdates"
            | "core.ignorecase"
            | "core.symlinks"
            // Platform-conditional `git init` probe: macOS only.
            | "core.precomposeunicode"
            // Repository-format extensions recorded by `git init`.
            | "extensions.objectformat"
            | "extensions.refstorage"
            // Written by `initialize_generated_repository` when the snapshot
            // contains gitlinks.
            | "submodule.active"
    )
}

fn audit_generated_metadata(
    workspace: &Path,
    repositories: &[SnapshotRepositoryStats],
) -> Result<()> {
    for repository in repositories {
        let git_dir = workspace.join(&repository.relative_path).join(".git");
        ensure!(
            git_dir.is_dir(),
            "generated Git directory missing: {}",
            git_dir.display()
        );
        ensure!(
            !git_dir.join("objects/info/alternates").exists(),
            "generated repository retained an object alternate: {}",
            repository.relative_path.display()
        );
        let hooks_dir = git_dir.join("hooks");
        if hooks_dir.exists() {
            ensure!(
                fs::read_dir(&hooks_dir)
                    .with_context(|| format!(
                        "reading generated hooks directory {}",
                        hooks_dir.display()
                    ))?
                    .next()
                    .is_none(),
                "generated repository retained hook files: {}",
                repository.relative_path.display()
            );
        }
        let repository_path = workspace.join(&repository.relative_path);
        let config_keys = git_output(
            &repository_path,
            &["config", "--local", "--name-only", "--list", "-z"],
        )?;
        for key in split_nul(&config_keys.stdout) {
            let key = std::str::from_utf8(key).context("generated Git config key is not UTF-8")?;
            ensure!(
                is_permitted_generated_config_key(&key.to_ascii_lowercase()),
                "generated Git config contains forbidden key {key:?} for {}",
                repository.relative_path.display()
            );
        }
        let refs = git_output(&repository_path, &["for-each-ref", "--format=%(refname)"])?;
        ensure!(
            refs.stdout.is_empty(),
            "generated repository retained refs for {}: {}",
            repository.relative_path.display(),
            String::from_utf8_lossy(&refs.stdout)
        );
    }
    Ok(())
}

fn ensure_repository_root(path: &Path) -> Result<()> {
    ensure!(
        path.is_dir(),
        "repository path is not a directory: {}",
        path.display()
    );
    let inside = git_stdout_text(path, &["rev-parse", "--is-inside-work-tree"])?;
    ensure!(
        inside == "true",
        "path is not a Git worktree: {}",
        path.display()
    );
    let prefix = git_output(path, &["rev-parse", "--show-prefix"])?.stdout;
    ensure!(
        prefix.is_empty() || prefix == b"\n",
        "path must be the Git worktree root, not a nested directory: {}",
        path.display()
    );
    let reported_root = PathBuf::from(git_stdout_text(
        path,
        &["rev-parse", "--path-format=absolute", "--show-toplevel"],
    )?)
    .canonicalize()
    .with_context(|| format!("canonicalizing reported Git root for {}", path.display()))?;
    ensure!(
        reported_root == path.canonicalize()?,
        "Git worktree root does not match requested repository path: requested {}, reported {}",
        path.display(),
        reported_root.display()
    );
    Ok(())
}

fn git_config_bool(repo: &Path, key: &str, default: bool) -> Result<bool> {
    let mut command = git_command(repo);
    command.args(["config", "--bool", "--get", key]);
    let output = command
        .reliable_output()
        .with_context(|| format!("reading Git config {key} in {}", repo.display()))?;
    if output.status.success() {
        match output_text(output, "reading Git boolean config")?.as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            value => bail!("Git config {key} has non-boolean value {value:?}"),
        }
    } else if output.status.code() == Some(1) {
        Ok(default)
    } else {
        bail!(
            "reading Git config {key} failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr)
        )
    }
}

fn set_local_config(repo: &Path, key: &str, value: &str) -> Result<()> {
    git_output(repo, &["config", "--local", key, value])?;
    Ok(())
}

fn commit_gitlink_oid(repo: &Path, commit_oid: &str, path: &Path) -> Result<Option<String>> {
    let output = git_output_os(
        repo,
        &[
            OsString::from("ls-tree"),
            OsString::from("-z"),
            OsString::from(commit_oid),
            OsString::from("--"),
            path.as_os_str().to_owned(),
        ],
        None,
    )?;
    validate_nul_stream(&output.stdout, "git ls-tree")?;
    let mut records = split_nul(&output.stdout);
    let Some(record) = records.next() else {
        return Ok(None);
    };
    ensure!(
        records.next().is_none(),
        "multiple entries returned for {} in boundary commit {commit_oid}",
        path.display(),
    );
    let object_format = git_stdout_text(repo, &["rev-parse", "--show-object-format"])?;
    let entry = parse_tree_entry(record, &object_format)?;
    if entry.mode == "160000" {
        Ok(Some(entry.oid))
    } else {
        Ok(None)
    }
}

fn validate_index_flags(
    repo: &Path,
    entries: &[IndexEntry],
    safe_fsmonitor_hook: &Path,
) -> Result<()> {
    validate_index_flag_inventory(repo, entries, "-v", "assume-unchanged/skip-worktree", None)?;
    validate_index_flag_inventory(
        repo,
        entries,
        "-f",
        "fsmonitor-valid",
        Some(safe_fsmonitor_hook),
    )?;
    // Resolve-undo (REUC) state is deliberately NOT rejected here. It is an
    // optional index extension recording the pre-image stages of paths whose
    // conflicts were already resolved, it is never reported by
    // `git ls-files --stage`, and the carrier rebuilds the generated index from
    // that stage-0 listing alone, so it cannot reach the snapshot. The conflict
    // state that genuinely would is an unmerged entry, which
    // `parse_index_entries` rejects by stage. `validate_generated_repository`
    // asserts the generated index carries no resolve-undo state, which proves
    // the exclusion instead of assuming it.
    let diff_args = [
        "diff",
        "--cached",
        "--raw",
        "-z",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
    ];
    let mut visible_args = diff_args.to_vec();
    visible_args.push("--ita-visible-in-index");
    let mut invisible_args = diff_args.to_vec();
    invisible_args.push("--ita-invisible-in-index");
    ensure!(
        git_output(repo, &visible_args)?.stdout == git_output(repo, &invisible_args)?.stdout,
        "intent-to-add index state is unsupported; fully add or reset those paths before VM transfer"
    );
    Ok(())
}

fn validate_index_flag_inventory(
    repo: &Path,
    entries: &[IndexEntry],
    flag: &str,
    unsupported_state: &str,
    safe_fsmonitor_hook: Option<&Path>,
) -> Result<()> {
    let output = if let Some(hook) = safe_fsmonitor_hook {
        git_output_with_safe_fsmonitor(repo, &["ls-files", flag, "-z"], hook)?
    } else {
        git_output(repo, &["ls-files", flag, "-z"])?
    };
    validate_nul_stream(&output.stdout, &format!("git ls-files {flag}"))?;
    let mut flagged_paths = BTreeSet::new();
    for record in split_nul(&output.stdout) {
        ensure!(
            record.len() >= 3 && record[1] == b' ',
            "malformed git ls-files -v record"
        );
        ensure!(
            record[0] == b'H',
            "unsupported {unsupported_state} index flag tag {:?} for {}; clear special index state before VM transfer",
            record[0] as char,
            bytes_to_path(&record[2..])?.display()
        );
        flagged_paths.insert(bytes_to_path(&record[2..])?);
    }
    let entry_paths = entries.iter().map(|entry| entry.path.clone()).collect::<BTreeSet<_>>();
    ensure!(
        flagged_paths == entry_paths,
        "index path inventory differs between stage and {flag} flag plumbing in {}",
        repo.display(),
    );
    Ok(())
}

fn parse_index_entries(bytes: &[u8], object_format: &str) -> Result<Vec<IndexEntry>> {
    validate_nul_stream(bytes, "git ls-files --stage")?;
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for record in split_nul(bytes) {
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .context("index record has no path separator")?;
        let header = std::str::from_utf8(&record[..tab]).context("index header is not UTF-8")?;
        let fields = header.split(' ').collect::<Vec<_>>();
        ensure!(fields.len() == 3, "malformed index header {header:?}");
        let mode = fields[0];
        let oid = fields[1];
        let stage = fields[2];
        ensure!(
            ALLOWED_INDEX_MODES.contains(&mode),
            "unsupported index mode {mode:?}"
        );
        ensure!(
            stage == "0",
            "unmerged index entry at stage {stage} is unsupported"
        );
        validate_oid(oid, object_format)?;
        let path = bytes_to_path(&record[tab + 1..])?;
        validate_repo_relative_path(&path)?;
        ensure!(
            seen.insert(path.clone()),
            "duplicate index path {}",
            path.display()
        );
        entries.push(IndexEntry {
            mode: mode.to_string(),
            oid: oid.to_string(),
            path,
        });
    }
    Ok(entries)
}

fn parse_tree_entry(record: &[u8], object_format: &str) -> Result<IndexEntry> {
    let tab = record
        .iter()
        .position(|byte| *byte == b'\t')
        .context("tree record has no path separator")?;
    let header = std::str::from_utf8(&record[..tab]).context("tree header is not UTF-8")?;
    let fields = header.split(' ').collect::<Vec<_>>();
    ensure!(fields.len() == 3, "malformed tree header {header:?}");
    ensure!(
        ALLOWED_TREE_MODES.contains(&fields[0]),
        "unsupported tree mode {:?}",
        fields[0]
    );
    let expected_type = object_type_for_mode(fields[0])?;
    ensure!(
        fields[1] == expected_type,
        "tree mode {} has object type {:?}, expected {expected_type:?}",
        fields[0],
        fields[1]
    );
    validate_oid(fields[2], object_format)?;
    Ok(IndexEntry {
        mode: fields[0].to_string(),
        oid: fields[2].to_string(),
        path: bytes_to_path(&record[tab + 1..])?,
    })
}

fn object_type_for_mode(mode: &str) -> Result<&'static str> {
    match mode {
        "040000" => Ok("tree"),
        "100644" | "100755" | "120000" => Ok("blob"),
        "160000" => Ok("commit"),
        other => bail!("unsupported Git object mode {other:?}"),
    }
}

fn validate_oid(oid: &str, object_format: &str) -> Result<()> {
    let expected_len = match object_format {
        "sha1" => 40,
        "sha256" => 64,
        other => bail!("unsupported object format {other:?}"),
    };
    ensure!(
        oid.len() == expected_len
            && oid.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "invalid {object_format} object id {oid:?}"
    );
    ensure!(
        oid.bytes().any(|byte| byte != b'0'),
        "invalid all-zero {object_format} object id"
    );
    Ok(())
}

fn validate_repo_relative_path(path: &Path) -> Result<()> {
    ensure!(
        !path.as_os_str().is_empty(),
        "empty repository path is not allowed"
    );
    ensure!(
        !path.is_absolute(),
        "absolute repository path is not allowed: {}",
        path.display()
    );
    for component in path.components() {
        let Component::Normal(component) = component else {
            bail!("unsafe repository path component in {}", path.display());
        };
        let bytes = os_str_bytes(component);
        ensure!(!bytes.is_empty(), "empty repository path component");
        ensure!(
            !bytes.eq_ignore_ascii_case(b".git") && !bytes.eq_ignore_ascii_case(b".repo"),
            "reserved metadata path component in {}",
            path.display()
        );
    }
    Ok(())
}

fn directory_size(path: &Path) -> Result<u64> {
    if !path.exists() {
        return Ok(0);
    }
    let mut total = 0_u64;
    let mut pending = vec![path.to_path_buf()];
    while let Some(current) = pending.pop() {
        let metadata = fs::symlink_metadata(&current)
            .with_context(|| format!("reading snapshot metadata {}", current.display()))?;
        if metadata.is_file() {
            total = total.checked_add(metadata.len()).context("snapshot metadata size overflow")?;
        } else if metadata.is_dir() {
            for entry in fs::read_dir(&current)
                .with_context(|| format!("reading snapshot directory {}", current.display()))?
            {
                pending.push(entry?.path());
            }
        }
    }
    Ok(total)
}

fn unique_pack_name(relative_path: &Path) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in os_str_bytes(relative_path.as_os_str()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn validate_nul_stream(bytes: &[u8], operation: &str) -> Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    ensure!(
        bytes.last() == Some(&0),
        "{operation} returned a non-NUL-terminated record stream"
    );
    ensure!(
        bytes.first() != Some(&0) && !bytes.windows(2).any(|pair| pair == [0, 0]),
        "{operation} returned an empty record"
    );
    Ok(())
}

fn split_nul(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split(|byte| *byte == 0).filter(|record| !record.is_empty())
}

#[cfg(unix)]
fn bytes_to_path(bytes: &[u8]) -> Result<PathBuf> {
    ensure!(!bytes.contains(&0), "path contains NUL byte");
    Ok(PathBuf::from(OsString::from_vec(bytes.to_vec())))
}

#[cfg(not(unix))]
fn bytes_to_path(bytes: &[u8]) -> Result<PathBuf> {
    ensure!(!bytes.contains(&0), "path contains NUL byte");
    Ok(PathBuf::from(
        std::str::from_utf8(bytes).context("non-UTF-8 Git paths require a Unix host")?,
    ))
}

fn create_safe_fsmonitor_hook(path: &Path) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    // Git runs the hook through `sh` on both platforms; only unix needs — and
    // only unix has — an executable bit for it.
    #[cfg(unix)]
    options.mode(0o700);
    let mut hook = options
        .open(path)
        .with_context(|| format!("creating isolated fsmonitor hook {}", path.display()))?;
    hook.write_all(b"#!/bin/sh\nset -eu\ntest \"$1\" = 2\nprintf '%s\\0' \"$2\"\n")
        .context("writing isolated fsmonitor hook")?;
    hook.sync_all().context("syncing isolated fsmonitor hook")?;
    Ok(())
}

/// Render a hook path the way Git's own hook runner expects to receive it.
///
/// Git-for-Windows executes a `core.fsmonitor` value by handing it to `sh`,
/// which treats a backslash as an escape character and silently destroys a
/// native Windows path — the hook then fails to launch and Git falls back to a
/// full scan without an error, which would make
/// `validate_index_flag_inventory` depend on undefined behaviour. Forward
/// slashes are accepted everywhere on Windows. POSIX paths are passed through
/// untouched because a backslash is a legal character in a POSIX filename.
fn git_hook_path(path: &Path) -> Result<OsString> {
    #[cfg(windows)]
    {
        let text = path.to_str().context("isolated fsmonitor hook path is not valid UTF-8")?;
        Ok(OsString::from(text.replace('\\', "/")))
    }
    #[cfg(not(windows))]
    {
        Ok(path.as_os_str().to_owned())
    }
}

#[cfg(unix)]
fn os_str_bytes(value: &OsStr) -> &[u8] {
    value.as_bytes()
}

/// The lossless byte view of an `OsStr` on non-unix hosts.
///
/// `OsStr::as_encoded_bytes` returns the WTF-8 encoding, so two distinct
/// `OsStr` values never share a byte string. The previous
/// `to_str().unwrap_or("")` fallback collapsed every non-UTF-8 name to the
/// empty slice, which would make `unique_pack_name` hash two different
/// submodule paths to the same pack filename.
#[cfg(not(unix))]
fn os_str_bytes(value: &OsStr) -> &[u8] {
    value.as_encoded_bytes()
}

fn git_stdout_text(repo: &Path, args: &[&str]) -> Result<String> {
    output_text(git_output(repo, args)?, "reading Git command output")
}

fn output_text(output: Output, operation: &str) -> Result<String> {
    let mut stdout = String::from_utf8(output.stdout)
        .with_context(|| format!("{operation} returned non-UTF-8 output"))?;
    while stdout.ends_with(['\n', '\r']) {
        stdout.pop();
    }
    Ok(stdout)
}

fn git_output(repo: &Path, args: &[&str]) -> Result<Output> {
    let args = args.iter().map(OsString::from).collect::<Vec<_>>();
    git_output_os(repo, &args, None)
}

fn git_output_with_safe_fsmonitor(
    repo: &Path,
    args: &[&str],
    safe_fsmonitor_hook: &Path,
) -> Result<Output> {
    let mut command = git_command(repo);
    command
        .env("GIT_CONFIG_COUNT", "4")
        .env("GIT_CONFIG_KEY_1", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_1", git_hook_path(safe_fsmonitor_hook)?)
        .env("GIT_CONFIG_KEY_3", "core.fsmonitorHookVersion")
        .env("GIT_CONFIG_VALUE_3", "2")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    run_checked(command, "reading Git index flags with isolated fsmonitor")
}

fn git_output_os(repo: &Path, args: &[OsString], input: Option<&[u8]>) -> Result<Output> {
    let mut command = git_command(repo);
    command.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let command_description = format!("{command:?}");
    let mut child = command.spawn().with_context(|| format!("starting {command_description}"))?;
    if let Some(input) = input {
        child
            .stdin
            .take()
            .context("opening Git command stdin")?
            .write_all(input)
            .context("writing Git command stdin")?;
    }
    let output = child
        .reliable_wait_with_output()
        .with_context(|| format!("waiting for {command_description}"))?;
    ensure!(
        output.status.success(),
        "Git command failed ({command_description}): {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output)
}

fn git_command(repo: &Path) -> Command {
    let mut command = sanitized_git_command();
    command.arg("-C").arg(repo);
    command
}

fn sanitized_git_command() -> Command {
    let mut command = Command::new("git");
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_device())
        .env("GIT_CONFIG_SYSTEM", null_device())
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_PROTOCOL_FROM_USER", "0")
        .env("GIT_CONFIG_COUNT", "3")
        .env("GIT_CONFIG_KEY_0", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_0", null_device())
        .env("GIT_CONFIG_KEY_1", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_1", "false")
        .env("GIT_CONFIG_KEY_2", "protocol.allow")
        .env("GIT_CONFIG_VALUE_2", "never")
        .env("LC_ALL", "C")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_CEILING_DIRECTORIES");
    command
}

fn run_checked(mut command: Command, operation: &str) -> Result<Output> {
    let description = format!("{command:?}");
    let output = command
        .reliable_output()
        .with_context(|| format!("{operation}: starting {description}"))?;
    ensure!(
        output.status.success(),
        "{operation} failed ({description}): {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output)
}

fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEST_LOG_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn create(test_name: &str) -> Self {
            let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/logs");
            fs::create_dir_all(&directory).expect("create source snapshot test log directory");
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock after Unix epoch")
                .as_nanos();
            let sequence = TEST_LOG_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = directory.join(format!(
                "source-snapshot-{test_name}-{}-{nanos}-{sequence}.log",
                std::process::id()
            ));
            let file = OpenOptions::new().create_new(true).write(true).open(&path).unwrap_or_else(
                |error| panic!("create unique test log {}: {error}", path.display()),
            );
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<[u8]>) {
            self.file
                .write_all(message.as_ref())
                .unwrap_or_else(|error| panic!("write test log {}: {error}", self.path.display()));
            self.file
                .write_all(b"\n")
                .unwrap_or_else(|error| panic!("write test log {}: {error}", self.path.display()));
            self.file
                .flush()
                .unwrap_or_else(|error| panic!("flush test log {}: {error}", self.path.display()));
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let _ = self.file.flush();
                let bytes = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "source snapshot test failed; full log: {} ({bytes} bytes)",
                    self.path.display()
                );
            }
        }
    }

    /// Keep Windows' plain-file symlink representation out of Unix builds.
    ///
    /// This deliberately uses an irrefutable pattern: compiling the test fails
    /// if another representation is made available on Unix without updating
    /// the Unix materialization and verification paths.
    #[cfg(unix)]
    #[test]
    fn unix_symlink_representation_is_native_only() {
        let mut log = TestLog::create("unix-symlink-representation-native-only");
        let SymlinkRepresentation::Native { directory } =
            SymlinkRepresentation::Native { directory: false };

        assert!(!directory, "fixture preserves its native file-link kind");
        log.record("Unix compilation exposes only the native symlink representation");
    }

    fn run_logged_command(log: &mut TestLog, mut command: Command, operation: &str) -> Output {
        command
            .env("GIT_AUTHOR_NAME", "AH Source Snapshot Test")
            .env("GIT_AUTHOR_EMAIL", "source-snapshot@example.invalid")
            .env("GIT_COMMITTER_NAME", "AH Source Snapshot Test")
            .env("GIT_COMMITTER_EMAIL", "source-snapshot@example.invalid")
            .env("GIT_AUTHOR_DATE", "2001-02-03T04:05:06Z")
            .env("GIT_COMMITTER_DATE", "2001-02-03T04:05:06Z");
        let description = format!("{command:?}");
        let output = command.reliable_output().unwrap_or_else(|error| {
            panic!(
                "{operation}: start {description}: {error}; full log: {}",
                log.path().display()
            )
        });
        log.record(format!(
            "$ {description}\noperation={operation}\nstatus={}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        assert!(
            output.status.success(),
            "{operation} failed with {}; full log: {} ({} bytes)",
            output.status,
            log.path().display(),
            fs::metadata(log.path()).map(|metadata| metadata.len()).unwrap_or(0)
        );
        output
    }

    fn run_git(log: &mut TestLog, repo: &Path, args: &[&str]) -> Output {
        let mut command = sanitized_git_command();
        command.arg("-C").arg(repo).args(args);
        run_logged_command(log, command, "Git command")
    }

    fn run_git_expect_failure(log: &mut TestLog, repo: &Path, args: &[&str]) -> Output {
        let mut command = sanitized_git_command();
        command.arg("-C").arg(repo).args(args);
        let description = format!("{command:?}");
        let output = command.reliable_output().unwrap_or_else(|error| {
            panic!(
                "start expected-failure Git command {description}: {error}; full log: {}",
                log.path().display()
            )
        });
        log.record(format!(
            "$ {description}\nexpected=failure\nstatus={}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        assert!(
            !output.status.success(),
            "Git command unexpectedly succeeded; full log: {}",
            log.path().display()
        );
        output
    }

    fn git_text(log: &mut TestLog, repo: &Path, args: &[&str]) -> String {
        output_text(run_git(log, repo, args), "test Git command").unwrap_or_else(|error| {
            panic!(
                "decode Git output: {error}; full log: {}",
                log.path().display()
            )
        })
    }

    fn init_test_repository(log: &mut TestLog, path: &Path, object_format: &str) {
        fs::create_dir_all(path).expect("create test repository directory");
        let empty_template = path.parent().expect("repository parent").join(format!(
            ".empty-template-{}",
            path.file_name().expect("repository basename").to_string_lossy()
        ));
        fs::create_dir_all(&empty_template).expect("create empty test Git template");
        let mut command = sanitized_git_command();
        command
            .arg("init")
            .arg("--quiet")
            .arg("--initial-branch=main")
            .arg(format!("--object-format={object_format}"))
            .arg(format!("--template={}", empty_template.display()))
            .arg(path);
        run_logged_command(log, command, "initialize test repository");
        run_git(
            log,
            path,
            &["config", "user.name", "AH Source Snapshot Test"],
        );
        run_git(
            log,
            path,
            &["config", "user.email", "source-snapshot@example.invalid"],
        );
    }

    fn commit_all(log: &mut TestLog, repo: &Path, message: &str) -> String {
        run_git(log, repo, &["add", "-A"]);
        run_git(log, repo, &["commit", "--quiet", "-m", message]);
        git_text(log, repo, &["rev-parse", "HEAD"])
    }

    fn inspect_test_repository(log: &mut TestLog, repo: &Path) -> (TempDir, RepositorySource) {
        let support = tempfile::Builder::new()
            .prefix("ah-source-snapshot-inspection-")
            .tempdir()
            .expect("create source inspection support directory");
        let safe_fsmonitor_hook = support.path().join("fsmonitor-hook");
        create_safe_fsmonitor_hook(&safe_fsmonitor_hook).expect("create safe fsmonitor hook");
        let mut required_commits = BTreeSet::new();
        let source = inspect_repository(
            repo,
            Path::new(""),
            &mut required_commits,
            &safe_fsmonitor_hook,
        )
        .unwrap_or_else(|error| {
            panic!(
                "inspect test repository: {error:#}; full log: {}",
                log.path().display()
            )
        });
        (support, source)
    }

    fn batch_check_process_count() -> usize {
        BATCH_CHECK_PROCESS_COUNT.with(std::cell::Cell::get)
    }

    /// Create an NTFS directory junction, the reparse point that a Git tree can
    /// never represent and that the traversal must therefore refuse to follow.
    ///
    /// `mklink /J` needs no privilege, unlike `CreateSymbolicLinkW`, which is
    /// exactly why junctions are the realistic hostile reparse point on a
    /// default Windows box.
    #[cfg(windows)]
    fn make_junction(log: &mut TestLog, link: &Path, target: &Path) {
        let mut command = Command::new("cmd");
        command.arg("/c").arg("mklink").arg("/J").arg(link).arg(target);
        run_logged_command(log, command, "create NTFS junction");
        let metadata = fs::symlink_metadata(link).expect("read created junction");
        assert!(
            metadata.file_type().is_symlink(),
            "fixture did not create a reparse point at {}; full log: {}",
            link.display(),
            log.path().display()
        );
    }

    /// Write a Git blob and stage it at `relative` with an explicit index mode.
    ///
    /// This is how a `120000` entry is created on a host that cannot make
    /// symbolic links: the mode lives only in the index, and Git materializes
    /// the worktree side itself.
    #[cfg(windows)]
    fn stage_blob_with_mode(
        log: &mut TestLog,
        repo: &Path,
        relative: &str,
        mode: &str,
        contents: &[u8],
    ) -> String {
        use ah_process_output::ReliableWaitWithOutput;
        let mut command = sanitized_git_command();
        command
            .arg("-C")
            .arg(repo)
            .args(["hash-object", "-w", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("start git hash-object");
        child
            .stdin
            .take()
            .expect("open git hash-object stdin")
            .write_all(contents)
            .expect("write git hash-object stdin");
        let output = child.reliable_wait_with_output().expect("wait for git hash-object");
        assert!(
            output.status.success(),
            "git hash-object failed: {}; full log: {}",
            String::from_utf8_lossy(&output.stderr),
            log.path().display()
        );
        let oid = output_text(output, "git hash-object").expect("decode git hash-object output");
        run_git(
            log,
            repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("{mode},{oid},{relative}"),
            ],
        );
        oid
    }

    /// True when this process may create a symbolic link. Windows requires
    /// `SeCreateSymbolicLinkPrivilege`, which Developer Mode grants.
    #[cfg(windows)]
    fn windows_symlinks_are_creatable(fixture: &Path) -> bool {
        let probe = fixture.join("symlink-privilege-probe");
        let target = fixture.join("symlink-privilege-target");
        if fs::write(&target, b"probe").is_err() {
            return false;
        }
        let creatable = std::os::windows::fs::symlink_file(&target, &probe).is_ok();
        let _ = fs::remove_file(&probe);
        let _ = fs::remove_file(&target);
        creatable
    }

    #[cfg(unix)]
    fn recursive_file_inventory(root: &Path) -> Vec<(PathBuf, u32, Vec<u8>)> {
        let mut inventory = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            let mut entries = fs::read_dir(&directory)
                .unwrap_or_else(|error| {
                    panic!("read inventory directory {}: {error}", directory.display())
                })
                .collect::<std::io::Result<Vec<_>>>()
                .expect("collect inventory directory");
            entries.sort_by_key(std::fs::DirEntry::file_name);
            for entry in entries.into_iter().rev() {
                let path = entry.path();
                let metadata = fs::symlink_metadata(&path).expect("read inventory metadata");
                let relative =
                    path.strip_prefix(root).expect("inventory path under root").to_path_buf();
                if metadata.is_dir() {
                    pending.push(path);
                } else if metadata.file_type().is_symlink() {
                    inventory.push((
                        relative,
                        metadata.permissions().mode() & 0o777,
                        os_str_bytes(
                            fs::read_link(&path).expect("read inventory symlink").as_os_str(),
                        )
                        .to_vec(),
                    ));
                } else {
                    inventory.push((
                        relative,
                        metadata.permissions().mode() & 0o777,
                        fs::read(&path).expect("read inventory file"),
                    ));
                }
            }
        }
        inventory.sort_by(|left, right| left.0.cmp(&right.0));
        inventory
    }

    /// Regression: the generated-config allowlist must cover every key the
    /// host's own `git init` writes, on whatever platform the suite runs.
    ///
    /// The allowlist was originally assembled by observing a Linux host, so it
    /// omitted `core.precomposeunicode` — a probe result `git init` records on
    /// macOS only — and `audit_generated_metadata` rejected every snapshot on
    /// macOS while passing everywhere else. Asserting against a live `git init`
    /// instead of a hard-coded expectation means the same defect on any future
    /// platform (or any new conditional key a git upgrade starts emitting) is
    /// caught here, in a fast unit test, rather than in whichever integration
    /// test happens to build a snapshot.
    ///
    /// This deliberately does NOT assert the allowlist is minimal: entries such
    /// as `core.symlinks` (Windows/FAT) and `extensions.refstorage` (reftable)
    /// are legitimately absent on a macOS/Linux ext4 host.
    #[test]
    fn generated_config_allowlist_covers_every_key_git_init_emits_on_this_host() {
        let mut log = TestLog::create("generated-config-allowlist-platform-defaults");
        let temp = tempfile::TempDir::new().expect("create git-init probe directory");
        let probe = temp.path().join("probe");

        // Same construction path as `initialize_generated_repository`: the
        // sanitized command neutralises global/system config, so anything that
        // shows up is a git built-in or a platform probe result.
        let mut init = sanitized_git_command();
        init.arg("init").arg("--quiet").arg(&probe);
        run_logged_command(&mut log, init, "probe git init");

        let listed = run_git(
            &mut log,
            &probe,
            &["config", "--local", "--name-only", "--list", "-z"],
        );
        let emitted: Vec<String> = split_nul(&listed.stdout)
            .map(|key| {
                std::str::from_utf8(key).expect("git config key is UTF-8").to_ascii_lowercase()
            })
            .collect();
        assert!(
            !emitted.is_empty(),
            "`git init` must write some local config; full log: {}",
            log.path().display()
        );

        let unlisted: Vec<&String> =
            emitted.iter().filter(|key| !is_permitted_generated_config_key(key)).collect();
        assert!(
            unlisted.is_empty(),
            "`git init` on this host emits config key(s) missing from the generated-config \
             allowlist: {unlisted:?} (all emitted: {emitted:?}); full log: {}",
            log.path().display()
        );
    }

    #[test]
    fn batch_object_validation_checks_every_request_in_one_process() {
        let mut log = TestLog::create("batch-object-validation");
        let fixture = tempfile::Builder::new()
            .prefix("ah-source-snapshot-batch-objects-")
            .tempdir()
            .expect("create batch object fixture");

        for object_format in ["sha1", "sha256"] {
            let workspace = fixture.path().join(object_format);
            init_test_repository(&mut log, &workspace, object_format);
            for index in 0..2048 {
                fs::write(
                    workspace.join(format!("tracked-{index:03}.txt")),
                    format!("unique tracked payload {object_format} {index}\n"),
                )
                .expect("write unique tracked fixture");
            }
            fs::write(workspace.join("duplicate-a.txt"), b"duplicate payload\n")
                .expect("write first duplicate fixture");
            fs::write(workspace.join("duplicate-b.txt"), b"duplicate payload\n")
                .expect("write second duplicate fixture");
            commit_all(&mut log, &workspace, "batch validation fixture");

            let (_support, mut source) = inspect_test_repository(&mut log, &workspace);
            assert!(
                source.entries.len() > 2048,
                "fixture must exceed normal pipe capacity and distinguish a bounded batch from \
                 process-per-object validation; full log: {}",
                log.path().display()
            );
            let duplicate_oid = source
                .entries
                .iter()
                .find(|entry| entry.path == Path::new("duplicate-a.txt"))
                .expect("first duplicate index entry")
                .oid
                .clone();
            assert_eq!(
                source.entries.iter().filter(|entry| entry.oid == duplicate_oid).count(),
                2,
                "fixture must submit duplicate OIDs positionally; full log: {}",
                log.path().display()
            );

            let before = batch_check_process_count();
            let object_ids = collect_snapshot_object_ids(&source).unwrap_or_else(|error| {
                panic!(
                    "validate {object_format} snapshot objects: {error:#}; full log: {}",
                    log.path().display()
                )
            });
            assert_eq!(
                batch_check_process_count() - before,
                1,
                "one repository collection must spawn exactly one cat-file batch process; \
                 full log: {}",
                log.path().display()
            );
            for entry in &source.entries {
                assert!(
                    entry.is_gitlink() || object_ids.contains(&entry.oid),
                    "tracked entry {} was omitted from the validated object set; full log: {}",
                    entry.path.display(),
                    log.path().display()
                );
            }
            for boundary in &source.boundary_commits {
                assert!(
                    object_ids.contains(boundary),
                    "boundary commit was omitted from the validated object set; full log: {}",
                    log.path().display()
                );
            }

            let final_index = source.entries.len() - 1;
            let original_oid = source.entries[final_index].oid.clone();
            source.entries[final_index].oid = source.head_oid.clone();
            let before = batch_check_process_count();
            let wrong_type = collect_snapshot_object_ids(&source)
                .expect_err("a commit substituted for the final index blob must fail closed");
            assert_eq!(batch_check_process_count() - before, 1);
            log.record(format!(
                "{object_format} wrong-type rejection: {wrong_type:#}"
            ));
            assert!(
                format!("{wrong_type:#}").contains("is commit, not a blob"),
                "unexpected wrong-type error: {wrong_type:#}; full log: {}",
                log.path().display()
            );

            let missing_payload = fixture.path().join(format!("missing-{object_format}.txt"));
            fs::write(
                &missing_payload,
                format!(
                    "unstored object payload for {object_format} {}\n",
                    source.head_oid
                ),
            )
            .expect("write missing-object payload");
            let missing_oid = git_text(
                &mut log,
                &workspace,
                &[
                    "hash-object",
                    missing_payload.to_str().expect("UTF-8 missing payload path"),
                ],
            );
            run_git_expect_failure(&mut log, &workspace, &["cat-file", "-e", &missing_oid]);
            source.entries[final_index].oid = missing_oid.clone();
            let before = batch_check_process_count();
            let missing = collect_snapshot_object_ids(&source)
                .expect_err("a missing final index blob must fail closed");
            assert_eq!(batch_check_process_count() - before, 1);
            log.record(format!(
                "{object_format} missing-object rejection: {missing:#}"
            ));
            assert!(
                format!("{missing:#}").contains("is missing from"),
                "unexpected missing-object error: {missing:#}; full log: {}",
                log.path().display()
            );
            source.entries[final_index].oid = original_oid;
        }
    }

    #[test]
    fn batch_check_parser_rejects_truncated_reordered_and_malformed_output() {
        let mut log = TestLog::create("batch-check-parser");
        let oid_a = "0123456789012345678901234567890123456789";
        let oid_b = "abcdefabcdefabcdefabcdefabcdefabcdefabcd";
        let requests = vec![
            ObjectTypeRequest {
                oid: oid_a.to_string(),
                expected_type: "blob",
                description: "first duplicate-aware request".to_string(),
            },
            ObjectTypeRequest {
                oid: oid_b.to_string(),
                expected_type: "tree",
                description: "final request".to_string(),
            },
        ];
        let cases = [
            (format!("{oid_a} blob\n").into_bytes(), "returned 1 records"),
            (
                format!("{oid_b} tree\n{oid_a} blob\n").into_bytes(),
                "returned object ID",
            ),
            (
                format!("{oid_a} blob\n{oid_b} missing\n").into_bytes(),
                "is missing from",
            ),
            (
                format!("{oid_a} blob\n{oid_b} delta\n").into_bytes(),
                "unexpected object type",
            ),
            (
                format!("{oid_a} blob extra\n{oid_b} tree\n").into_bytes(),
                "malformed",
            ),
            (
                format!("{oid_a} blob\n{oid_b} tree\n{oid_a} blob\n").into_bytes(),
                "returned 3 records",
            ),
            (
                format!("{oid_a} \n{oid_b} tree\n").into_bytes(),
                "malformed",
            ),
            (
                {
                    let mut output = format!("{oid_a} blob\n{oid_b} tree\n").into_bytes();
                    output[0] = 0xff;
                    output
                },
                "not UTF-8",
            ),
            (
                format!("{oid_a} blob\n{oid_b} tree").into_bytes(),
                "not newline terminated",
            ),
        ];
        for (output, expected_error) in cases {
            let error = validate_batch_check_output(Path::new("fixture"), &requests, &output)
                .expect_err("malformed batch-check output must fail closed");
            log.record(format!("rejected output as {error:#}"));
            assert!(
                format!("{error:#}").contains(expected_error),
                "unexpected parser error: {error:#}; full log: {}",
                log.path().display()
            );
        }

        let duplicate_requests = vec![requests[0].clone(), requests[0].clone()];
        let duplicate_output = format!("{oid_a} blob\n{oid_a} blob\n");
        validate_batch_check_output(
            Path::new("fixture"),
            &duplicate_requests,
            duplicate_output.as_bytes(),
        )
        .unwrap_or_else(|error| {
            panic!(
                "positionally repeated OIDs must remain valid: {error:#}; full log: {}",
                log.path().display()
            )
        });
        let truncated_duplicate = format!("{oid_a} blob\n");
        let error = validate_batch_check_output(
            Path::new("fixture"),
            &duplicate_requests,
            truncated_duplicate.as_bytes(),
        )
        .expect_err("collapsing duplicate OID responses must fail closed");
        assert!(format!("{error:#}").contains("returned 1 records"));
        log.record(format!(
            "rejected collapsed duplicate response as {error:#}"
        ));
    }

    #[test]
    fn batch_check_output_reader_drains_and_rejects_oversized_streams() {
        let mut log = TestLog::create("batch-check-bounded-output");
        let payload = vec![b'x'; 8 * 1024 + 17];
        let mut oversized = io::Cursor::new(payload.clone());
        let error = read_to_end_bounded(&mut oversized, 31, "test stdout")
            .expect_err("oversized child output must fail closed");
        assert_eq!(
            oversized.position(),
            payload.len() as u64,
            "the reader must drain excess output so the child cannot block; full log: {}",
            log.path().display()
        );
        assert!(
            format!("{error:#}").contains("exceeded 31 bytes"),
            "unexpected oversized-output error: {error:#}; full log: {}",
            log.path().display()
        );
        log.record(format!(
            "drained oversized output and rejected it: {error:#}"
        ));

        let mut exact = io::Cursor::new(b"exactly bounded".to_vec());
        let exact_limit = exact.get_ref().len();
        let retained = read_to_end_bounded(&mut exact, exact_limit, "test stderr")
            .expect("output at the exact limit must be retained");
        assert_eq!(retained, b"exactly bounded");
        assert_eq!(exact.position(), exact_limit as u64);
    }

    #[test]
    fn rejects_archive_and_git_administration_paths() {
        let mut log = TestLog::create("rejects-unsafe-paths");
        for path in [
            "../escape",
            "/absolute",
            ".git/config",
            "nested/.GiT/hooks/post-checkout",
            ".repo/manifest.xml",
            "nested/../../escape",
        ] {
            assert!(
                validate_repo_relative_path(Path::new(path)).is_err(),
                "unsafe path should be rejected: {path:?}; full log: {}",
                log.path().display()
            );
            log.record(format!("rejected unsafe path {path:?}"));
        }
        assert!(validate_repo_relative_path(Path::new("safe/newline\nname")).is_ok());
        assert!(validate_repo_relative_path(Path::new("safe/-leading-dash")).is_ok());
        assert!(validate_oid("ABCDEFABCDEFABCDEFABCDEFABCDEFABCDEFABCD", "sha1").is_err());
        assert!(validate_oid(&"0".repeat(40), "sha1").is_err());
        assert!(
            parse_index_entries(
                b"100644 0123456789012345678901234567890123456789 0\tunterminated",
                "sha1"
            )
            .is_err()
        );
        assert!(
            parse_index_entries(
                b"100644 0123456789012345678901234567890123456789 0\tvalid\0\0",
                "sha1"
            )
            .is_err(),
            "a trailing empty record must be rejected; full log: {}",
            log.path().display()
        );
        assert!(
            parse_index_entries(
                b"100644 0123456789012345678901234567890123456789 2\tconflicted\0",
                "sha1"
            )
            .is_err(),
            "an unmerged index stage must be rejected; full log: {}",
            log.path().display()
        );
        log.record(
            "accepted safe newline/leading-dash paths and rejected uppercase OID/malformed NUL streams",
        );
    }

    #[test]
    fn parses_nul_delimited_index_paths_without_line_splitting() {
        let mut log = TestLog::create("parses-nul-index");
        let oid = "0123456789012345678901234567890123456789";
        let input = format!("100644 {oid} 0\tline\nname\0100755 {oid} 0\t-leading\0");
        let entries = parse_index_entries(input.as_bytes(), "sha1").expect("parse index");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, Path::new("line\nname"));
        assert_eq!(entries[1].path, Path::new("-leading"));
        #[cfg(unix)]
        {
            let mut non_utf8 = format!("100644 {oid} 0\tnon-utf8-").into_bytes();
            non_utf8.extend_from_slice(b"\xff\0");
            let entries = parse_index_entries(&non_utf8, "sha1").expect("parse non-UTF-8 path");
            assert_eq!(os_str_bytes(entries[0].path.as_os_str()), b"non-utf8-\xff");
        }
        log.record(format!("parsed entries: {entries:?}"));
    }

    #[test]
    fn rejects_special_index_flags_hard_links_and_fifos() {
        let mut log = TestLog::create("rejects-special-source-state");
        let fixture = tempfile::Builder::new()
            .prefix("ah-source-snapshot-rejections-")
            .tempdir()
            .expect("create rejection fixture");
        let workspace = fixture.path().join("workspace");
        init_test_repository(&mut log, &workspace, "sha1");
        fs::write(workspace.join("tracked.txt"), b"tracked baseline\n")
            .expect("write tracked baseline");
        commit_all(&mut log, &workspace, "baseline");

        for (set_flag, clear_flag) in [
            ("--assume-unchanged", "--no-assume-unchanged"),
            ("--skip-worktree", "--no-skip-worktree"),
        ] {
            run_git(
                &mut log,
                &workspace,
                &["update-index", set_flag, "tracked.txt"],
            );
            let error = build_isolated_git_snapshot(&workspace)
                .expect_err("special index state must fail closed");
            log.record(format!("{set_flag} rejection: {error:#}"));
            assert!(
                error.to_string().contains("assume-unchanged/skip-worktree"),
                "unexpected {set_flag} error: {error:#}; full log: {}",
                log.path().display()
            );
            run_git(
                &mut log,
                &workspace,
                &["update-index", clear_flag, "tracked.txt"],
            );
        }

        let test_fsmonitor = fixture.path().join("test-fsmonitor-hook");
        create_safe_fsmonitor_hook(&test_fsmonitor).expect("create test fsmonitor hook");
        let test_fsmonitor_value =
            git_hook_path(&test_fsmonitor).expect("render test fsmonitor hook path");
        run_git(
            &mut log,
            &workspace,
            &[
                "config",
                "core.fsmonitor",
                test_fsmonitor_value.to_str().expect("UTF-8 fsmonitor path"),
            ],
        );
        let mut enable_fsmonitor = Command::new("git");
        enable_fsmonitor.arg("-C").arg(&workspace).args([
            "update-index",
            "--fsmonitor",
            "--fsmonitor-valid",
            "tracked.txt",
        ]);
        run_logged_command(
            &mut log,
            enable_fsmonitor,
            "mark index entry fsmonitor-valid",
        );
        let fsmonitor_error = build_isolated_git_snapshot(&workspace)
            .expect_err("fsmonitor-valid index state must fail closed");
        log.record(format!("fsmonitor-valid rejection: {fsmonitor_error:#}"));
        assert!(
            fsmonitor_error.to_string().contains("fsmonitor-valid"),
            "unexpected fsmonitor-valid error: {fsmonitor_error:#}; full log: {}",
            log.path().display()
        );
        let mut disable_fsmonitor = Command::new("git");
        disable_fsmonitor.arg("-C").arg(&workspace).args([
            "update-index",
            "--no-fsmonitor-valid",
            "--no-fsmonitor",
            "tracked.txt",
        ]);
        run_logged_command(
            &mut log,
            disable_fsmonitor,
            "clear fsmonitor-valid index state",
        );

        fs::write(workspace.join("intent.txt"), b"intent-to-add bytes\n")
            .expect("write intent-to-add path");
        run_git(
            &mut log,
            &workspace,
            &["add", "--intent-to-add", "--", "intent.txt"],
        );
        let intent_error = build_isolated_git_snapshot(&workspace)
            .expect_err("intent-to-add index state must fail closed");
        log.record(format!("intent-to-add rejection: {intent_error:#}"));
        assert!(
            intent_error.to_string().contains("intent-to-add"),
            "unexpected intent-to-add error: {intent_error:#}; full log: {}",
            log.path().display()
        );
        run_git(&mut log, &workspace, &["reset", "--", "intent.txt"]);
        fs::remove_file(workspace.join("intent.txt")).expect("remove intent-to-add path");

        let outside = fixture.path().join("outside-secret");
        fs::write(&outside, b"outside hard-linked bytes").expect("write outside hardlink source");
        fs::remove_file(workspace.join("tracked.txt")).expect("remove tracked path for hardlink");
        fs::hard_link(&outside, workspace.join("tracked.txt")).expect("create tracked hardlink");
        let hardlink_error = build_isolated_git_snapshot(&workspace)
            .expect_err("hard-linked tracked input must fail closed");
        log.record(format!("hardlink rejection: {hardlink_error:#}"));
        assert!(
            hardlink_error.to_string().contains("hard-linked"),
            "unexpected hardlink error: {hardlink_error:#}; full log: {}",
            log.path().display()
        );

        fs::remove_file(workspace.join("tracked.txt")).expect("remove tracked hardlink");
        // The final case is "the tracked leaf is a filesystem object no Git
        // tree can express". The two platforms reach it through different
        // objects — a FIFO on unix, a junction on Windows — but the rejection
        // is the same one and neither platform loses coverage.
        #[cfg(unix)]
        {
            let mut mkfifo = Command::new("mkfifo");
            mkfifo.arg(workspace.join("tracked.txt"));
            run_logged_command(&mut log, mkfifo, "create tracked FIFO");
        }
        #[cfg(windows)]
        {
            let junction_target = fixture.path().join("junction-target");
            fs::create_dir(&junction_target).expect("create junction target directory");
            make_junction(&mut log, &workspace.join("tracked.txt"), &junction_target);
        }
        let special_error = build_isolated_git_snapshot(&workspace)
            .expect_err("a tracked special file must fail closed without blocking");
        log.record(format!("special-file rejection: {special_error:#}"));
        assert!(
            special_error.to_string().contains("unsupported filesystem type"),
            "unexpected special-file error: {special_error:#}; full log: {}",
            log.path().display()
        );
    }

    #[cfg(unix)]
    #[test]
    fn hostile_git_filters_fsmonitor_and_hooks_never_execute_on_host() {
        let mut log = TestLog::create("rejects-host-git-helper-execution");
        let fixture = tempfile::Builder::new()
            .prefix("ah-source-snapshot-hostile-git-helpers-")
            .tempdir()
            .expect("create hostile Git helper fixture");
        let workspace = fixture.path().join("workspace");
        init_test_repository(&mut log, &workspace, "sha1");
        fs::write(
            workspace.join(".gitattributes"),
            b"clean.bin filter=evil-clean\nprocess.bin filter=evil-process\n",
        )
        .expect("write hostile attributes fixture");
        fs::write(workspace.join("clean.bin"), b"clean baseline\n")
            .expect("write clean-filter baseline");
        fs::write(workspace.join("process.bin"), b"process baseline\n")
            .expect("write process-filter baseline");
        commit_all(&mut log, &workspace, "hostile helper baseline");

        let clean_bytes = b"raw clean-filter bytes\0\r\n\xff";
        let process_bytes = b"raw process-filter bytes\0\n\xfe";
        fs::write(workspace.join("clean.bin"), clean_bytes)
            .expect("write dirty clean-filter bytes");
        fs::write(workspace.join("process.bin"), process_bytes)
            .expect("write dirty process-filter bytes");

        let clean_marker = fixture.path().join("clean-filter-executed");
        let process_marker = fixture.path().join("process-filter-executed");
        let fsmonitor_marker = fixture.path().join("fsmonitor-executed");
        let hook_marker = fixture.path().join("hook-executed");
        let clean_helper = fixture.path().join("evil-clean-filter");
        let process_helper = fixture.path().join("evil-process-filter");
        let fsmonitor_helper = fixture.path().join("evil-fsmonitor");
        let hooks = fixture.path().join("evil-hooks");
        fs::create_dir(&hooks).expect("create hostile hooks directory");

        for (path, body) in [
            (
                &clean_helper,
                format!(
                    "#!/bin/sh\nset -eu\ntouch '{}'\ncat\n",
                    clean_marker.display()
                ),
            ),
            (
                &process_helper,
                format!(
                    "#!/bin/sh\nset -eu\ntouch '{}'\nexit 97\n",
                    process_marker.display()
                ),
            ),
            (
                &fsmonitor_helper,
                format!(
                    "#!/bin/sh\nset -eu\ntouch '{}'\nprintf '%s\\0' \"${{2:-}}\"\n",
                    fsmonitor_marker.display()
                ),
            ),
        ] {
            fs::write(path, body).expect("write hostile Git helper");
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))
                .expect("make hostile Git helper executable");
        }
        let post_checkout = hooks.join("post-checkout");
        fs::write(
            &post_checkout,
            format!("#!/bin/sh\ntouch '{}'\n", hook_marker.display()),
        )
        .expect("write hostile checkout hook");
        fs::set_permissions(&post_checkout, fs::Permissions::from_mode(0o755))
            .expect("make hostile checkout hook executable");

        run_git(
            &mut log,
            &workspace,
            &[
                "config",
                "filter.evil-clean.clean",
                clean_helper.to_str().expect("UTF-8 clean helper path"),
            ],
        );
        run_git(
            &mut log,
            &workspace,
            &["config", "filter.evil-clean.required", "true"],
        );
        run_git(
            &mut log,
            &workspace,
            &[
                "config",
                "filter.evil-process.process",
                process_helper.to_str().expect("UTF-8 process helper path"),
            ],
        );
        run_git(
            &mut log,
            &workspace,
            &["config", "filter.evil-process.required", "true"],
        );
        run_git(
            &mut log,
            &workspace,
            &[
                "config",
                "core.hooksPath",
                hooks.to_str().expect("UTF-8 hooks path"),
            ],
        );
        // Configure fsmonitor last. No unsanitized host Git command may run
        // after this point; the snapshot call exercises every production host
        // Git invocation under the hardened command environment.
        run_git(
            &mut log,
            &workspace,
            &[
                "config",
                "core.fsmonitor",
                fsmonitor_helper.to_str().expect("UTF-8 fsmonitor path"),
            ],
        );

        let snapshot = build_isolated_git_snapshot(&workspace).unwrap_or_else(|error| {
            panic!(
                "build snapshot from hostile repository: {error:#}; full log: {}",
                log.path().display()
            )
        });
        let generated = snapshot.workspace_path();
        assert_eq!(
            fs::read(generated.join("clean.bin")).expect("read generated clean-filter path"),
            clean_bytes,
            "clean-filter path was not copied byte-for-byte; full log: {}",
            log.path().display()
        );
        assert_eq!(
            fs::read(generated.join("process.bin")).expect("read generated process-filter path"),
            process_bytes,
            "process-filter path was not copied byte-for-byte; full log: {}",
            log.path().display()
        );
        for marker in [
            &clean_marker,
            &process_marker,
            &fsmonitor_marker,
            &hook_marker,
        ] {
            assert!(
                !marker.exists(),
                "repository-controlled Git helper executed: {}; full log: {}",
                marker.display(),
                log.path().display()
            );
        }
        log.record(format!("snapshot stats: {:?}", snapshot.stats()));
    }

    #[test]
    fn rejects_unmerged_index_state_and_strips_resolve_undo_metadata() {
        let mut log = TestLog::create("rejects-conflict-index-state");
        let fixture = tempfile::Builder::new()
            .prefix("ah-source-snapshot-conflict-index-")
            .tempdir()
            .expect("create conflict fixture");
        let workspace = fixture.path().join("workspace");
        init_test_repository(&mut log, &workspace, "sha1");
        fs::write(workspace.join("conflict.txt"), b"baseline\n").expect("write conflict baseline");
        commit_all(&mut log, &workspace, "baseline");
        run_git(&mut log, &workspace, &["checkout", "-q", "-b", "other"]);
        fs::write(workspace.join("conflict.txt"), b"other\n").expect("write other branch");
        commit_all(&mut log, &workspace, "other change");
        run_git(&mut log, &workspace, &["checkout", "-q", "main"]);
        fs::write(workspace.join("conflict.txt"), b"main\n").expect("write main branch");
        commit_all(&mut log, &workspace, "main change");
        run_git_expect_failure(&mut log, &workspace, &["merge", "--no-edit", "other"]);

        let unmerged_error = build_isolated_git_snapshot(&workspace)
            .expect_err("an unmerged index must fail closed");
        log.record(format!("unmerged rejection: {unmerged_error:#}"));
        assert!(
            format!("{unmerged_error:#}").contains("unmerged index entry"),
            "unexpected unmerged error: {unmerged_error:#}; full log: {}",
            log.path().display()
        );

        fs::write(workspace.join("conflict.txt"), b"resolved\n").expect("write resolution");
        run_git(&mut log, &workspace, &["add", "conflict.txt"]);
        let resolve_undo = run_git(&mut log, &workspace, &["ls-files", "--resolve-undo", "-z"]);
        assert!(
            !resolve_undo.stdout.is_empty(),
            "fixture did not retain resolve-undo metadata; full log: {}",
            log.path().display()
        );
        // Resolving the conflict leaves REUC behind in the host index, and no
        // Git command commits or clears it, so refusing it would strand every
        // operator who has ever resolved a merge. It is index bookkeeping that
        // `git ls-files --stage` never reports, so the carrier simply does not
        // carry it: the snapshot succeeds and the generated index is clean.
        let snapshot = build_isolated_git_snapshot(&workspace)
            .expect("resolve-undo metadata must not block a snapshot");
        let generated = snapshot.workspace_path();
        let generated_resolve_undo =
            run_git(&mut log, generated, &["ls-files", "--resolve-undo", "-z"]);
        assert!(
            generated_resolve_undo.stdout.is_empty(),
            "generated index retained resolve-undo metadata: {:?}; full log: {}",
            String::from_utf8_lossy(&generated_resolve_undo.stdout),
            log.path().display()
        );
        assert_eq!(
            fs::read(generated.join("conflict.txt")).expect("read generated resolution"),
            b"resolved\n",
            "the resolved worktree bytes must survive the snapshot; full log: {}",
            log.path().display()
        );
        let host_resolve_undo =
            run_git(&mut log, &workspace, &["ls-files", "--resolve-undo", "-z"]);
        assert!(
            !host_resolve_undo.stdout.is_empty(),
            "snapshotting must not mutate the host resolve-undo state; full log: {}",
            log.path().display()
        );
    }

    #[test]
    fn excludes_untracked_only_submodule_state_without_losing_initialized_gitlinks() {
        let mut log = TestLog::create("untracked-only-submodule");
        let fixture = tempfile::Builder::new()
            .prefix("ah-source-snapshot-untracked-submodule-")
            .tempdir()
            .expect("create untracked submodule fixture");
        let child_origin = fixture.path().join("child-origin");
        let workspace = fixture.path().join("workspace");

        init_test_repository(&mut log, &child_origin, "sha1");
        fs::write(child_origin.join("tracked.txt"), b"child tracked\n")
            .expect("write child tracked file");
        let child_head = commit_all(&mut log, &child_origin, "child baseline");

        init_test_repository(&mut log, &workspace, "sha1");
        fs::write(workspace.join("root.txt"), b"root tracked\n").expect("write root tracked file");
        run_git(
            &mut log,
            &workspace,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "--quiet",
                "--",
                child_origin.to_str().expect("UTF-8 fixture path"),
                "child",
            ],
        );
        let root_head = commit_all(&mut log, &workspace, "root baseline");
        fs::write(
            workspace.join("child/untracked-secret"),
            b"must remain on host",
        )
        .expect("write child untracked secret");

        let snapshot = build_isolated_git_snapshot(&workspace).unwrap_or_else(|error| {
            panic!(
                "build untracked-only submodule snapshot: {error:#}; full log: {}",
                log.path().display()
            )
        });
        let generated = snapshot.workspace_path();
        assert_eq!(
            git_text(&mut log, generated, &["rev-parse", "HEAD"]),
            root_head
        );
        assert_eq!(
            git_text(&mut log, &generated.join("child"), &["rev-parse", "HEAD"]),
            child_head
        );
        assert!(
            !generated.join("child/untracked-secret").exists(),
            "untracked child content crossed isolation boundary; full log: {}",
            log.path().display()
        );
        let submodule_status =
            run_git(&mut log, generated, &["submodule", "status", "--recursive"]);
        assert!(
            submodule_status.stdout.first() == Some(&b' ')
                && submodule_status
                    .stdout
                    .windows(child_head.len())
                    .any(|window| window == child_head.as_bytes()),
            "initialized gitlink identity was not retained; full log: {}",
            log.path().display()
        );
    }

    /// A deinitialized (or never-initialized) submodule is refused with an
    /// error that names the submodule and the command that fixes it, not the
    /// misleading "nested directory" rejection Git's upward root search used
    /// to produce (seen by the production layer-4 Dockerfile budget test in a
    /// checkout whose `agent-harbor-public` submodule was not initialized).
    #[test]
    fn rejects_an_uninitialized_submodule_with_an_actionable_error() {
        let mut log = TestLog::create("uninitialized-submodule");
        let fixture = tempfile::Builder::new()
            .prefix("ah-source-snapshot-uninitialized-submodule-")
            .tempdir()
            .expect("create uninitialized submodule fixture");
        let child_origin = fixture.path().join("child-origin");
        let workspace = fixture.path().join("workspace");

        init_test_repository(&mut log, &child_origin, "sha1");
        fs::write(child_origin.join("tracked.txt"), b"child tracked\n")
            .expect("write child tracked file");
        commit_all(&mut log, &child_origin, "child baseline");

        init_test_repository(&mut log, &workspace, "sha1");
        fs::write(workspace.join("root.txt"), b"root tracked\n").expect("write root tracked file");
        run_git(
            &mut log,
            &workspace,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "--quiet",
                "--",
                child_origin.to_str().expect("UTF-8 fixture path"),
                "child",
            ],
        );
        commit_all(&mut log, &workspace, "root baseline");
        // `deinit` leaves the empty directory a fresh clone has before
        // `git submodule update --init`.
        run_git(
            &mut log,
            &workspace,
            &["submodule", "deinit", "--quiet", "--force", "--", "child"],
        );
        assert!(
            workspace.join("child").is_dir() && !workspace.join("child/.git").exists(),
            "deinit must leave an empty submodule directory; full log: {}",
            log.path().display()
        );

        let error = build_isolated_git_snapshot(&workspace)
            .expect_err("an uninitialized submodule must be refused, not omitted");
        let message = format!("{error:#}");
        log.record(format!("uninitialized submodule rejection: {message}"));
        assert!(
            message.contains("tracked submodule child is not initialized")
                && message.contains("git submodule update --init -- child"),
            "the rejection must name the submodule and the remedy: {message}; full log: {}",
            log.path().display()
        );
        assert!(
            !message.contains("nested directory"),
            "the misleading worktree-root rejection must not be what the user sees: {message}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn builds_deterministic_recursive_snapshot_without_host_metadata_or_untracked_files() {
        let mut log = TestLog::create("recursive-real-git");
        let fixture = tempfile::Builder::new()
            .prefix("ah-source-snapshot-real-git-")
            .tempdir()
            .expect("create real Git fixture");
        let leaf_origin = fixture.path().join("leaf-origin");
        let platform_origin = fixture.path().join("platform-origin");
        let workspace = fixture.path().join("workspace");

        init_test_repository(&mut log, &leaf_origin, "sha1");
        fs::write(leaf_origin.join("leaf.bin"), b"leaf baseline\0bytes")
            .expect("write leaf baseline");
        fs::write(leaf_origin.join("removed-leaf.txt"), b"remove me")
            .expect("write leaf deletion baseline");
        let leaf_a = commit_all(&mut log, &leaf_origin, "leaf A");

        init_test_repository(&mut log, &platform_origin, "sha1");
        fs::write(platform_origin.join("platform.txt"), b"platform A\n")
            .expect("write platform baseline");
        run_git(
            &mut log,
            &platform_origin,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "--quiet",
                "--",
                leaf_origin.to_str().expect("UTF-8 fixture path"),
                "deps/leaf",
            ],
        );
        run_git(
            &mut log,
            &platform_origin,
            &[
                "config",
                "-f",
                ".gitmodules",
                "submodule.deps/leaf.url",
                "https://example.invalid/leaf.git",
            ],
        );
        let platform_a = commit_all(&mut log, &platform_origin, "platform A");

        init_test_repository(&mut log, &workspace, "sha1");
        fs::create_dir_all(workspace.join("nested")).expect("create tracked nested directory");
        fs::write(workspace.join("nested/file.txt"), b"nested baseline\n")
            .expect("write tracked nested file");
        fs::write(workspace.join("binary.dat"), b"root baseline\0bytes")
            .expect("write root binary baseline");
        fs::write(workspace.join("script.sh"), b"#!/bin/sh\nexit 0\n").expect("write root script");
        fs::write(
            workspace.join("worktree-executable.sh"),
            b"#!/bin/sh\nexit 0\n",
        )
        .expect("write worktree executable baseline");
        fs::write(workspace.join("staged.txt"), b"root baseline\n").expect("write staged baseline");
        fs::write(workspace.join("removed-root.txt"), b"remove me")
            .expect("write root deletion baseline");
        fs::create_dir_all(workspace.join("removed-tree/deep"))
            .expect("create tracked deletion tree");
        fs::write(
            workspace.join("removed-tree/deep/file.txt"),
            b"remove nested tree",
        )
        .expect("write tracked nested deletion baseline");
        fs::write(workspace.join("line\nname"), b"newline path\n").expect("write newline path");
        fs::write(workspace.join("-leading"), b"leading dash path\n")
            .expect("write leading-dash path");
        fs::write(workspace.join(".gitignore"), b"target/\nignored/\n")
            .expect("write root ignore file");
        symlink("nested/file.txt", workspace.join("tracked-link")).expect("create tracked symlink");
        run_git(
            &mut log,
            &workspace,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "--quiet",
                "--",
                platform_origin.to_str().expect("UTF-8 fixture path"),
                "platform",
            ],
        );
        run_git(
            &mut log,
            &workspace,
            &[
                "config",
                "-f",
                ".gitmodules",
                "submodule.platform.url",
                "https://example.invalid/platform.git",
            ],
        );
        run_git(
            &mut log,
            &workspace.join("platform"),
            &[
                "config",
                "submodule.deps/leaf.url",
                leaf_origin.to_str().expect("UTF-8 fixture path"),
            ],
        );
        run_git(
            &mut log,
            &workspace,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "update",
                "--init",
                "--recursive",
            ],
        );
        let root_head = commit_all(&mut log, &workspace, "root A");
        fs::write(
            workspace.join("host-history-secret"),
            b"must not enter bounded pack",
        )
        .expect("write unrelated history secret");
        let unrelated_history_commit = commit_all(&mut log, &workspace, "unrelated history");
        run_git(&mut log, &workspace, &["reset", "--hard", &root_head]);

        let platform = workspace.join("platform");
        let leaf = platform.join("deps/leaf");
        run_git(
            &mut log,
            &platform,
            &["config", "user.name", "AH Source Snapshot Test"],
        );
        run_git(
            &mut log,
            &platform,
            &["config", "user.email", "source-snapshot@example.invalid"],
        );
        run_git(
            &mut log,
            &leaf,
            &["config", "user.name", "AH Source Snapshot Test"],
        );
        run_git(
            &mut log,
            &leaf,
            &["config", "user.email", "source-snapshot@example.invalid"],
        );

        fs::write(leaf.join("leaf.bin"), b"leaf B\0bytes").expect("write leaf B");
        let leaf_b = commit_all(&mut log, &leaf, "leaf B");
        run_git(&mut log, &platform, &["add", "deps/leaf"]);
        fs::write(platform.join("platform.txt"), b"platform B\n").expect("write platform B");
        let platform_b = commit_all(&mut log, &platform, "platform B");
        run_git(&mut log, &workspace, &["add", "platform"]);

        fs::write(leaf.join("leaf.bin"), b"leaf C\0bytes").expect("write leaf C");
        let leaf_c = commit_all(&mut log, &leaf, "leaf C");
        fs::write(platform.join("platform.txt"), b"platform C\n").expect("write platform C");
        run_git(&mut log, &platform, &["add", "platform.txt"]);
        run_git(
            &mut log,
            &platform,
            &["commit", "--quiet", "-m", "platform C"],
        );
        let platform_c = git_text(&mut log, &platform, &["rev-parse", "HEAD"]);

        fs::write(workspace.join("staged.txt"), b"staged index bytes\0")
            .expect("write staged root bytes");
        run_git(&mut log, &workspace, &["add", "staged.txt"]);
        fs::write(
            workspace.join("staged.txt"),
            b"current worktree bytes\0after stage",
        )
        .expect("write unstaged root bytes");
        fs::write(workspace.join("binary.dat"), b"dirty root\0binary\xff")
            .expect("write dirty root binary");
        fs::set_permissions(
            workspace.join("script.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .expect("stage executable mode");
        run_git(&mut log, &workspace, &["add", "script.sh"]);
        fs::set_permissions(
            workspace.join("script.sh"),
            fs::Permissions::from_mode(0o644),
        )
        .expect("restore dirty non-executable mode");
        fs::set_permissions(
            workspace.join("worktree-executable.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .expect("make tracked worktree file executable without staging");
        fs::remove_file(workspace.join("tracked-link")).expect("replace tracked symlink");
        symlink("../outside-target", workspace.join("tracked-link"))
            .expect("create dirty escaping symlink target");
        fs::remove_file(workspace.join("removed-root.txt")).expect("delete root tracked file");
        fs::remove_dir_all(workspace.join("removed-tree")).expect("delete tracked directory tree");
        fs::write(platform.join("platform.txt"), b"dirty platform bytes\n")
            .expect("write dirty platform bytes");
        fs::write(leaf.join("leaf.bin"), b"dirty leaf\0binary\xfe")
            .expect("write dirty leaf bytes");
        fs::remove_file(leaf.join("removed-leaf.txt")).expect("delete leaf tracked file");

        fs::create_dir_all(workspace.join("target")).expect("create ignored target");
        fs::write(
            workspace.join("target/host-build-secret"),
            b"must not cross",
        )
        .expect("write ignored build secret");
        fs::write(workspace.join("untracked-root-secret"), b"must not cross")
            .expect("write root untracked secret");
        fs::write(
            platform.join("untracked-platform-secret"),
            b"must not cross",
        )
        .expect("write platform untracked secret");
        fs::write(leaf.join("untracked-leaf-secret"), b"must not cross")
            .expect("write leaf untracked secret");

        run_git(
            &mut log,
            &workspace,
            &["branch", "-m", "sensitive/root-branch"],
        );
        let secret_config = fixture.path().join("host-secret.gitconfig");
        fs::write(
            &secret_config,
            b"[credential]\n\thelper = !false\n[http]\n\textraHeader = Authorization: Bearer host-secret\n",
        )
        .expect("write host-only included config");
        run_git(
            &mut log,
            &workspace,
            &[
                "config",
                "remote.origin.url",
                "https://host-user:host-token@example.invalid/private.git",
            ],
        );
        run_git(
            &mut log,
            &workspace,
            &[
                "config",
                "credential.helper",
                "!false host-credential-helper",
            ],
        );
        run_git(
            &mut log,
            &workspace,
            &[
                "config",
                "include.path",
                secret_config.to_str().expect("UTF-8 config path"),
            ],
        );
        let hostile_hook = fixture.path().join("host-fsmonitor-hook");
        fs::write(
            &hostile_hook,
            format!(
                "#!/bin/sh\ntouch {}\nexit 1\n",
                fixture.path().join("fsmonitor-ran").display()
            ),
        )
        .expect("write hostile fsmonitor hook");
        fs::set_permissions(&hostile_hook, fs::Permissions::from_mode(0o755))
            .expect("make hostile hook executable");
        run_git(
            &mut log,
            &workspace,
            &[
                "config",
                "core.fsmonitor",
                hostile_hook.to_str().expect("UTF-8 hook path"),
            ],
        );
        fs::create_dir_all(workspace.join(".git/hooks")).expect("create source hooks directory");
        fs::write(
            workspace.join(".git/hooks/post-checkout"),
            b"#!/bin/sh\nexit 99\n",
        )
        .expect("write source-only hook");
        let alternate_repo = fixture.path().join("alternate");
        init_test_repository(&mut log, &alternate_repo, "sha1");
        fs::write(alternate_repo.join("alternate.txt"), b"alternate object")
            .expect("write alternate object");
        commit_all(&mut log, &alternate_repo, "alternate");
        fs::create_dir_all(workspace.join(".git/objects/info"))
            .expect("create source alternates directory");
        fs::write(
            workspace.join(".git/objects/info/alternates"),
            format!("{}\n", alternate_repo.join(".git/objects").display()),
        )
        .expect("write source alternate");

        let root_head_platform = git_text(&mut log, &workspace, &["rev-parse", "HEAD:platform"]);
        let root_index_platform = git_text(&mut log, &workspace, &["rev-parse", ":platform"]);
        let platform_head_leaf = git_text(&mut log, &platform, &["rev-parse", "HEAD:deps/leaf"]);
        let platform_index_leaf = git_text(&mut log, &platform, &["rev-parse", ":deps/leaf"]);
        assert_eq!(root_head_platform, platform_a, "root HEAD fixture gitlink");
        assert_eq!(
            root_index_platform, platform_b,
            "root index fixture gitlink"
        );
        assert_eq!(platform_head_leaf, leaf_b, "platform HEAD fixture gitlink");
        assert_eq!(
            platform_index_leaf, leaf_b,
            "platform index fixture gitlink"
        );
        assert_ne!(
            platform_c, platform_b,
            "platform worktree HEAD must diverge from root index"
        );
        assert_ne!(
            leaf_c, leaf_b,
            "leaf worktree HEAD must diverge from platform index"
        );

        let first = build_isolated_git_snapshot(&workspace).unwrap_or_else(|error| {
            panic!(
                "build first isolated snapshot: {error:#}; full log: {}",
                log.path().display()
            )
        });
        // The transfer is a function of repository state, not the host object
        // store's current loose/packed representation. Repack every level
        // between builds so the byte-for-byte comparison enforces that
        // boundary with real recursive repositories.
        for repo in [&workspace, &platform, &leaf] {
            run_git(&mut log, repo, &["repack", "-ad"]);
        }
        let second = build_isolated_git_snapshot(&workspace).unwrap_or_else(|error| {
            panic!(
                "build second isolated snapshot: {error:#}; full log: {}",
                log.path().display()
            )
        });
        log.record(format!(
            "first stats: {:?}\nrepositories: {:#?}",
            first.stats(),
            first.repositories()
        ));

        assert_eq!(
            first.stats().repository_count,
            3,
            "full log: {}",
            log.path().display()
        );
        assert_eq!(
            first.stats(),
            second.stats(),
            "snapshot stats must be deterministic; full log: {}",
            log.path().display()
        );
        assert_eq!(
            recursive_file_inventory(first.workspace_path()),
            recursive_file_inventory(second.workspace_path()),
            "snapshot bytes and modes must be deterministic; full log: {}",
            log.path().display()
        );

        let generated = first.workspace_path();
        let generated_platform = generated.join("platform");
        let generated_leaf = generated_platform.join("deps/leaf");
        assert_eq!(
            git_text(&mut log, generated, &["rev-parse", "HEAD"]),
            root_head
        );
        assert_eq!(
            git_text(
                &mut log,
                generated_platform.as_path(),
                &["rev-parse", "HEAD"]
            ),
            platform_c
        );
        assert_eq!(
            git_text(&mut log, generated_leaf.as_path(), &["rev-parse", "HEAD"]),
            leaf_c
        );
        for (source, generated_repo, head) in [
            (workspace.as_path(), generated, root_head.as_str()),
            (
                platform.as_path(),
                generated_platform.as_path(),
                platform_c.as_str(),
            ),
            (leaf.as_path(), generated_leaf.as_path(), leaf_c.as_str()),
        ] {
            assert_eq!(
                git_text(&mut log, generated_repo, &["rev-parse", "HEAD"]),
                head
            );
            assert_eq!(
                git_text(
                    &mut log,
                    generated_repo,
                    &["rev-parse", "--is-shallow-repository"]
                ),
                "true"
            );
            let symbolic = {
                let mut command = sanitized_git_command();
                command.arg("-C").arg(generated_repo).args(["symbolic-ref", "--quiet", "HEAD"]);
                let output = command.reliable_output().expect("query detached HEAD");
                log.record(format!(
                    "detached HEAD query for {}: {:?}",
                    generated_repo.display(),
                    output.status
                ));
                output
            };
            assert_eq!(
                symbolic.status.code(),
                Some(1),
                "generated HEAD must be detached; full log: {}",
                log.path().display()
            );
            let status_args = [
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=no",
                "--ignore-submodules=none",
            ];
            assert_eq!(
                run_git(&mut log, generated_repo, &status_args).stdout,
                run_git(&mut log, source, &status_args).stdout,
                "tracked status differs for {}; full log: {}",
                source.display(),
                log.path().display()
            );
            assert!(
                run_git(
                    &mut log,
                    generated_repo,
                    &["fsck", "--full", "--no-reflogs"]
                )
                .status
                .success()
            );
            assert!(
                run_git(
                    &mut log,
                    generated_repo,
                    &["for-each-ref", "--format=%(refname)"]
                )
                .stdout
                .is_empty()
            );
        }

        assert_eq!(
            git_text(&mut log, generated, &["rev-parse", "HEAD:platform"]),
            platform_a
        );
        assert_eq!(
            git_text(&mut log, generated, &["rev-parse", ":platform"]),
            platform_b
        );
        assert_eq!(
            git_text(
                &mut log,
                &generated_platform,
                &["rev-parse", "HEAD:deps/leaf"]
            ),
            leaf_b
        );
        assert_eq!(
            git_text(&mut log, &generated_platform, &["rev-parse", ":deps/leaf"]),
            leaf_b
        );
        for (repo, oid) in [
            (generated_platform.as_path(), platform_a.as_str()),
            (generated_platform.as_path(), platform_b.as_str()),
            (generated_platform.as_path(), platform_c.as_str()),
            (generated_leaf.as_path(), leaf_a.as_str()),
            (generated_leaf.as_path(), leaf_b.as_str()),
            (generated_leaf.as_path(), leaf_c.as_str()),
        ] {
            let expression = format!("{oid}^{{commit}}");
            run_git(&mut log, repo, &["cat-file", "-e", &expression]);
        }
        run_git_expect_failure(
            &mut log,
            generated,
            &[
                "cat-file",
                "-e",
                &format!("{unrelated_history_commit}^{{commit}}"),
            ],
        );
        run_git(&mut log, generated, &["submodule", "status", "--recursive"]);

        assert_eq!(
            fs::read(generated.join("staged.txt")).expect("generated current bytes"),
            b"current worktree bytes\0after stage"
        );
        assert_eq!(
            run_git(&mut log, generated, &["show", ":staged.txt"]).stdout,
            b"staged index bytes\0"
        );
        assert_eq!(
            fs::read(generated.join("binary.dat")).expect("generated binary"),
            b"dirty root\0binary\xff"
        );
        assert!(!generated.join("removed-root.txt").exists());
        assert!(!generated.join("removed-tree").exists());
        assert_eq!(
            fs::read(generated.join("line\nname")).expect("generated newline path"),
            b"newline path\n"
        );
        assert_eq!(
            fs::read(generated.join("-leading")).expect("generated leading-dash path"),
            b"leading dash path\n"
        );
        assert_eq!(
            fs::read_link(generated.join("tracked-link")).expect("generated symlink"),
            Path::new("../outside-target")
        );
        assert_eq!(
            fs::metadata(generated.join("script.sh"))
                .expect("generated script metadata")
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        assert!(
            git_text(&mut log, generated, &["ls-files", "--stage", "script.sh"])
                .starts_with("100755 ")
        );
        assert_eq!(
            fs::metadata(generated.join("worktree-executable.sh"))
                .expect("generated unstaged executable metadata")
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        assert!(
            git_text(
                &mut log,
                generated,
                &["ls-files", "--stage", "worktree-executable.sh"]
            )
            .starts_with("100644 ")
        );
        assert_eq!(
            run_git(&mut log, generated, &["show", ":tracked-link"]).stdout,
            b"nested/file.txt"
        );
        assert_eq!(
            fs::read(generated_platform.join("platform.txt")).expect("generated platform bytes"),
            b"dirty platform bytes\n"
        );
        assert_eq!(
            fs::read(generated_leaf.join("leaf.bin")).expect("generated leaf bytes"),
            b"dirty leaf\0binary\xfe"
        );
        assert!(!generated_leaf.join("removed-leaf.txt").exists());
        for forbidden in [
            generated.join("target/host-build-secret"),
            generated.join("untracked-root-secret"),
            generated_platform.join("untracked-platform-secret"),
            generated_leaf.join("untracked-leaf-secret"),
        ] {
            assert!(
                !forbidden.exists(),
                "untracked or ignored path crossed: {}; full log: {}",
                forbidden.display(),
                log.path().display()
            );
        }
        assert!(
            !fixture.path().join("fsmonitor-ran").exists(),
            "source fsmonitor hook executed; full log: {}",
            log.path().display()
        );
        let fixture_path = fixture.path().to_string_lossy();
        for repository in first.repositories() {
            let git_dir = generated.join(&repository.relative_path).join(".git");
            assert!(
                git_dir.is_dir(),
                "fresh metadata must be a directory; full log: {}",
                log.path().display()
            );
            assert!(!git_dir.join("objects/info/alternates").exists());
            assert!(
                fs::read_dir(git_dir.join("hooks"))
                    .map(|mut entries| entries.next().is_none())
                    .unwrap_or(true)
            );
            let config = fs::read_to_string(git_dir.join("config")).expect("generated config");
            for secret in [
                "host-token",
                "credential",
                "remote ",
                "host-fsmonitor",
                "include",
                "url =",
                "sensitive/root-branch",
                fixture_path.as_ref(),
            ] {
                assert!(
                    !config.to_ascii_lowercase().contains(secret),
                    "generated config leaked {secret:?}; full log: {}",
                    log.path().display()
                );
            }
        }

        let sha256_repo = fixture.path().join("sha256-workspace");
        init_test_repository(&mut log, &sha256_repo, "sha256");
        fs::write(sha256_repo.join("sha256.txt"), b"sha256 source state\n")
            .expect("write sha256 file");
        let sha256_head = commit_all(&mut log, &sha256_repo, "sha256 root");
        let sha256_snapshot = build_isolated_git_snapshot(&sha256_repo).unwrap_or_else(|error| {
            panic!(
                "build SHA-256 snapshot: {error:#}; full log: {}",
                log.path().display()
            )
        });
        assert_eq!(sha256_head.len(), 64);
        assert_eq!(sha256_snapshot.repositories()[0].object_format, "sha256");
        assert_eq!(
            git_text(
                &mut log,
                sha256_snapshot.workspace_path(),
                &["rev-parse", "HEAD"]
            ),
            sha256_head
        );

        let saved_nested = fixture.path().join("saved-nested");
        fs::rename(workspace.join("nested"), &saved_nested).expect("move tracked parent directory");
        symlink(fixture.path(), workspace.join("nested"))
            .expect("replace tracked parent with symlink");
        let parent_escape_error = build_isolated_git_snapshot(&workspace)
            .expect_err("symlinked tracked parent must fail");
        log.record(format!("tracked parent rejection: {parent_escape_error:#}"));
        assert!(
            parent_escape_error.to_string().contains("is a symlink"),
            "unexpected parent escape error: {parent_escape_error:#}; full log: {}",
            log.path().display()
        );
        fs::remove_file(workspace.join("nested")).expect("remove parent escape symlink");
        fs::rename(&saved_nested, workspace.join("nested"))
            .expect("restore tracked parent directory");

        fs::remove_dir_all(&platform).expect("remove initialized platform fixture");
        symlink(&platform_origin, &platform).expect("replace submodule worktree with symlink");
        let submodule_escape_error =
            build_isolated_git_snapshot(&workspace).expect_err("symlinked submodule must fail");
        log.record(format!("submodule rejection: {submodule_escape_error:#}"));
        assert!(
            submodule_escape_error.to_string().contains("initialized real directory"),
            "unexpected submodule escape error: {submodule_escape_error:#}; full log: {}",
            log.path().display()
        );

        fs::remove_dir_all(fixture.path())
            .expect("remove every source repository and object store");
        run_git(&mut log, generated, &["fsck", "--full", "--no-reflogs"]);
        assert_eq!(
            run_git(&mut log, generated, &["show", ":staged.txt"]).stdout,
            b"staged index bytes\0",
            "generated snapshot retained a source-object dependency; full log: {}",
            log.path().display()
        );
        run_git(&mut log, generated, &["submodule", "status", "--recursive"]);

        log.record("all recursive isolated source-state assertions passed");
    }

    /// Pin the Windows half of the executable-mode rule against a future
    /// "simplification" back to worktree modes.
    ///
    /// The unix arm of
    /// `builds_deterministic_recursive_snapshot_without_host_metadata_or_untracked_files`
    /// asserts the *divergence* between the worktree bit and the index mode in
    /// both directions. Windows has no worktree bit at all — NTFS has none and
    /// Git-for-Windows writes `core.filemode=false` — so the index is the only
    /// surviving statement about executability. The guarantee that must hold is
    /// that it survives materialization untouched in both directions (a staged
    /// `100755` stays `100755`, an unstaged path stays `100644`) and that the
    /// generated checkout reports exactly the same tracked status as the
    /// source: neither losing the staged mode change nor inventing worktree
    /// dirt for the bit Windows cannot store.
    #[cfg(windows)]
    #[test]
    fn exec_bit_comes_from_the_index_on_windows() {
        let mut log = TestLog::create("windows-exec-bit-from-index");
        let fixture = tempfile::Builder::new()
            .prefix("ah-source-snapshot-windows-exec-bit-")
            .tempdir()
            .expect("create exec-bit fixture");
        let workspace = fixture.path().join("workspace");
        init_test_repository(&mut log, &workspace, "sha1");

        let executable_bytes = b"#!/bin/sh\nexit 0\n";
        let plain_bytes = b"#!/bin/sh\nexit 1\n";
        fs::write(workspace.join("script.sh"), executable_bytes).expect("write executable script");
        fs::write(workspace.join("plain.sh"), plain_bytes).expect("write plain script");
        commit_all(&mut log, &workspace, "exec-bit baseline");
        // `--chmod=+x` is how executability is expressed on a host with no
        // executable bit: it edits the index and nothing else.
        run_git(
            &mut log,
            &workspace,
            &["update-index", "--chmod=+x", "script.sh"],
        );
        assert!(
            git_text(&mut log, &workspace, &["ls-files", "--stage", "script.sh"])
                .starts_with("100755 "),
            "fixture failed to stage an executable index mode; full log: {}",
            log.path().display()
        );

        let snapshot = build_isolated_git_snapshot(&workspace).unwrap_or_else(|error| {
            panic!(
                "build Windows exec-bit snapshot: {error:#}; full log: {}",
                log.path().display()
            )
        });
        let generated = snapshot.workspace_path();

        assert!(
            git_text(&mut log, generated, &["ls-files", "--stage", "script.sh"])
                .starts_with("100755 "),
            "generated index lost the executable mode; full log: {}",
            log.path().display()
        );
        assert!(
            git_text(&mut log, generated, &["ls-files", "--stage", "plain.sh"])
                .starts_with("100644 "),
            "generated index invented an executable mode; full log: {}",
            log.path().display()
        );
        assert_eq!(
            fs::read(generated.join("script.sh")).expect("read generated executable script"),
            executable_bytes,
            "generated executable worktree bytes changed; full log: {}",
            log.path().display()
        );
        assert_eq!(
            fs::read(generated.join("plain.sh")).expect("read generated plain script"),
            plain_bytes,
            "generated plain worktree bytes changed; full log: {}",
            log.path().display()
        );
        // The staged mode change is real source state: `script.sh` is `100644`
        // in HEAD and `100755` in the index. The generated checkout must report
        // exactly the same tracked status as the source — neither losing the
        // staged mode change nor inventing worktree dirt for the missing bit.
        let status_args = ["status", "--porcelain=v1", "-z", "--untracked-files=no"];
        let generated_status = run_git(&mut log, generated, &status_args).stdout;
        assert_eq!(
            generated_status,
            run_git(&mut log, &workspace, &status_args).stdout,
            "generated tracked status differs from the source; full log: {}",
            log.path().display()
        );
        assert_eq!(
            generated_status,
            b"M  script.sh\0",
            "the staged executable-mode change was not preserved; full log: {}",
            log.path().display()
        );
        log.record("windows exec-bit assertions passed");
    }

    /// The load-bearing Windows symlink case.
    ///
    /// Git-for-Windows defaults to `core.symlinks=false` and then checks a
    /// `120000` index entry out as a plain file whose bytes are the target
    /// text. Classifying from the filesystem type alone would turn every
    /// tracked symbolic link into a `100644` regular file on the way to the
    /// Linux guest.
    #[cfg(windows)]
    #[test]
    fn symlinks_survive_a_core_symlinks_false_checkout() {
        let mut log = TestLog::create("windows-core-symlinks-false");
        let fixture = tempfile::Builder::new()
            .prefix("ah-source-snapshot-windows-symlinks-")
            .tempdir()
            .expect("create symlink fixture");
        let workspace = fixture.path().join("workspace");
        init_test_repository(&mut log, &workspace, "sha1");
        run_git(&mut log, &workspace, &["config", "core.symlinks", "false"]);

        fs::create_dir(workspace.join("nested")).expect("create nested directory");
        fs::write(workspace.join("nested/file.txt"), b"nested payload\n")
            .expect("write nested file");
        run_git(&mut log, &workspace, &["add", "nested/file.txt"]);
        let target = b"nested/file.txt";
        stage_blob_with_mode(&mut log, &workspace, "tracked-link", "120000", target);
        // A second link whose target escapes the repository, proving the
        // snapshot copies the link rather than resolving it.
        let escaping_target = b"../outside-target";
        stage_blob_with_mode(
            &mut log,
            &workspace,
            "escaping-link",
            "120000",
            escaping_target,
        );
        run_git(&mut log, &workspace, &["commit", "--quiet", "-m", "links"]);
        run_git(&mut log, &workspace, &["checkout", "--", "."]);

        // The fixture is only meaningful if Git really did materialize the
        // links as plain files; otherwise this test would silently exercise
        // the native-symlink path instead.
        for relative in ["tracked-link", "escaping-link"] {
            let metadata =
                fs::symlink_metadata(workspace.join(relative)).expect("read fixture link");
            assert!(
                metadata.is_file() && !metadata.file_type().is_symlink(),
                "fixture did not reproduce the core.symlinks=false representation for \
                 {relative}; full log: {}",
                log.path().display()
            );
        }

        let snapshot = build_isolated_git_snapshot(&workspace).unwrap_or_else(|error| {
            panic!(
                "build core.symlinks=false snapshot: {error:#}; full log: {}",
                log.path().display()
            )
        });
        let generated = snapshot.workspace_path();

        for (relative, expected) in [
            ("tracked-link", target.as_slice()),
            ("escaping-link", escaping_target.as_slice()),
        ] {
            assert!(
                git_text(&mut log, generated, &["ls-files", "--stage", relative])
                    .starts_with("120000 "),
                "generated index lost the symlink mode for {relative}; full log: {}",
                log.path().display()
            );
            assert_eq!(
                run_git(&mut log, generated, &["show", &format!(":{relative}")]).stdout,
                expected,
                "generated index blob is not the link target for {relative}; full log: {}",
                log.path().display()
            );
            assert_eq!(
                fs::read(generated.join(relative)).expect("read generated link representation"),
                expected,
                "generated worktree lost the link target for {relative}; full log: {}",
                log.path().display()
            );
        }
        let status_args = ["status", "--porcelain=v1", "-z", "--untracked-files=no"];
        let generated_status = run_git(&mut log, generated, &status_args).stdout;
        assert_eq!(
            generated_status,
            run_git(&mut log, &workspace, &status_args).stdout,
            "generated tracked status differs from the source; full log: {}",
            log.path().display()
        );
        assert!(
            generated_status.is_empty(),
            "generated worktree is dirty against its own index; full log: {}",
            log.path().display()
        );
        log.record("windows core.symlinks=false assertions passed");
    }

    /// The `core.symlinks=true` counterpart: a real reparse point must be read
    /// through `FSCTL_GET_REPARSE_POINT` and recreated as a real symbolic link.
    ///
    /// This is the only test that exercises the `REPARSE_DATA_BUFFER` parser
    /// end to end against a link the operating system produced, so it must
    /// never pass quietly when the privilege it needs is missing.
    #[cfg(windows)]
    #[test]
    fn core_symlinks_true_checkout_round_trips() {
        let mut log = TestLog::create("windows-core-symlinks-true");
        let fixture = tempfile::Builder::new()
            .prefix("ah-source-snapshot-windows-native-symlinks-")
            .tempdir()
            .expect("create native symlink fixture");
        if !windows_symlinks_are_creatable(fixture.path()) {
            let message = "SKIPPED core_symlinks_true_checkout_round_trips: this process lacks \
                           SeCreateSymbolicLinkPrivilege (enable Windows Developer Mode). The \
                           native-symlink traversal and reparse-buffer parser were NOT exercised.";
            log.record(message);
            writeln!(std::io::stderr().lock(), "{message}").ok();
            return;
        }

        let workspace = fixture.path().join("workspace");
        init_test_repository(&mut log, &workspace, "sha1");
        run_git(&mut log, &workspace, &["config", "core.symlinks", "true"]);
        fs::create_dir(workspace.join("nested")).expect("create nested directory");
        fs::write(workspace.join("nested/file.txt"), b"nested payload\n")
            .expect("write nested file");
        run_git(&mut log, &workspace, &["add", "nested/file.txt"]);
        let target = b"nested/file.txt";
        stage_blob_with_mode(&mut log, &workspace, "tracked-link", "120000", target);
        run_git(
            &mut log,
            &workspace,
            &["commit", "--quiet", "-m", "native link"],
        );
        run_git(&mut log, &workspace, &["checkout", "--", "tracked-link"]);

        let metadata =
            fs::symlink_metadata(workspace.join("tracked-link")).expect("read fixture link");
        assert!(
            metadata.file_type().is_symlink(),
            "Git did not create a native symbolic link even with core.symlinks=true; \
             full log: {}",
            log.path().display()
        );

        let snapshot = build_isolated_git_snapshot(&workspace).unwrap_or_else(|error| {
            panic!(
                "build core.symlinks=true snapshot: {error:#}; full log: {}",
                log.path().display()
            )
        });
        let generated = snapshot.workspace_path();
        let generated_metadata =
            fs::symlink_metadata(generated.join("tracked-link")).expect("read generated link");
        assert!(
            generated_metadata.file_type().is_symlink(),
            "generated checkout did not reproduce a native symbolic link; full log: {}",
            log.path().display()
        );
        assert_eq!(
            fs::read_link(generated.join("tracked-link")).expect("read generated link target"),
            fs::read_link(workspace.join("tracked-link")).expect("read source link target"),
            "reparse-buffer round trip changed the link target; full log: {}",
            log.path().display()
        );
        assert!(
            git_text(
                &mut log,
                generated,
                &["ls-files", "--stage", "tracked-link"]
            )
            .starts_with("120000 "),
            "generated index lost the symlink mode; full log: {}",
            log.path().display()
        );
        assert_eq!(
            run_git(&mut log, generated, &["show", ":tracked-link"]).stdout,
            target,
            "generated index blob is not the link target; full log: {}",
            log.path().display()
        );
        log.record("windows core.symlinks=true assertions passed");
    }

    /// Reparse points that are not symbolic links must never become a `120000`
    /// entry, and no reparse point of any tag may appear in a traversed parent
    /// component. Getting either rule wrong reintroduces exactly the path
    /// escape `O_NOFOLLOW` closes on unix, and nothing else in the suite would
    /// notice.
    #[cfg(windows)]
    #[test]
    fn rejects_junctions_and_unsupported_reparse_points() {
        let mut log = TestLog::create("windows-rejects-reparse-points");
        let fixture = tempfile::Builder::new()
            .prefix("ah-source-snapshot-windows-reparse-")
            .tempdir()
            .expect("create reparse fixture");
        let outside = fixture.path().join("outside");
        fs::create_dir(&outside).expect("create outside directory");
        fs::write(outside.join("secret.txt"), b"must not cross").expect("write outside secret");

        // (a) A traversed PARENT component replaced by a junction.
        let parent_workspace = fixture.path().join("parent-workspace");
        init_test_repository(&mut log, &parent_workspace, "sha1");
        fs::create_dir(parent_workspace.join("nested")).expect("create tracked parent");
        fs::write(
            parent_workspace.join("nested/file.txt"),
            b"nested payload\n",
        )
        .expect("write tracked nested file");
        commit_all(&mut log, &parent_workspace, "parent baseline");
        let saved_nested = fixture.path().join("saved-nested");
        fs::rename(parent_workspace.join("nested"), &saved_nested)
            .expect("move tracked parent aside");
        make_junction(&mut log, &parent_workspace.join("nested"), &outside);
        let parent_error = build_isolated_git_snapshot(&parent_workspace)
            .expect_err("a junction in a tracked parent must fail closed");
        log.record(format!("junction parent rejection: {parent_error:#}"));
        assert!(
            parent_error.to_string().contains("is a symlink or reparse point"),
            "unexpected junction parent error: {parent_error:#}; full log: {}",
            log.path().display()
        );

        // (b) A tracked SUBMODULE directory replaced by a junction. A junction
        // is not a symbolic link, so it is rejected one step earlier than the
        // unix "initialized real directory" message, by filesystem type.
        let child_origin = fixture.path().join("child-origin");
        init_test_repository(&mut log, &child_origin, "sha1");
        fs::write(child_origin.join("child.txt"), b"child payload\n")
            .expect("write child tracked file");
        commit_all(&mut log, &child_origin, "child baseline");
        let super_workspace = fixture.path().join("super-workspace");
        init_test_repository(&mut log, &super_workspace, "sha1");
        fs::write(super_workspace.join("root.txt"), b"root payload\n")
            .expect("write root tracked file");
        run_git(
            &mut log,
            &super_workspace,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "--quiet",
                "--",
                child_origin.to_str().expect("UTF-8 fixture path"),
                "child",
            ],
        );
        commit_all(&mut log, &super_workspace, "super baseline");
        fs::remove_dir_all(super_workspace.join("child")).expect("remove initialized submodule");
        make_junction(&mut log, &super_workspace.join("child"), &outside);
        let submodule_error = build_isolated_git_snapshot(&super_workspace)
            .expect_err("a junction at a tracked submodule must fail closed");
        log.record(format!("junction submodule rejection: {submodule_error:#}"));
        assert!(
            submodule_error.to_string().contains("unsupported filesystem type"),
            "unexpected junction submodule error: {submodule_error:#}; full log: {}",
            log.path().display()
        );

        // Nothing from outside the repositories may have been captured.
        assert!(
            outside.join("secret.txt").exists(),
            "the rejection path mutated the junction target; full log: {}",
            log.path().display()
        );
        drop(saved_nested);
        log.record("windows reparse-point rejections passed");
    }
}
