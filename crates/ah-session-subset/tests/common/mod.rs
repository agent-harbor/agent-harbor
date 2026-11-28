// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixtures shared by the WA3 session-subset tests: real Git workspaces in the
//! two supported shared-store layouts, a build recipe whose outputs show
//! whether it rebuilt, a stand-in for the snapshot and branch operations
//! (`CopyOperations`), the sandbox probe helpers and the shared scenarios.

#![allow(dead_code, clippy::expect_used, clippy::unwrap_used)]

use ah_process_output::{ReliableOutput as _, ReliableWaitWithOutput as _};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ah_domain_types::sandbox::SandboxKind;
use ah_domain_types::workspace_starting_point::{
    DescriptorKeyInputs, DescriptorMaterializer, DescriptorPlatform, DescriptorRecipe,
    DescriptorRepository, DescriptorSource, IncidentalPaths, WorkspaceStartingPointDescriptor,
};
use ah_session_subset::{
    Capture, CreatedBranch, ExecutorPlacement, FinishSubsetPlan, FinishSubsetReport, FinishTarget,
    SessionSubsetError, SessionSubsetRequest, SessionSubsetStore, SubsetOperations, finish_subset,
};

// ---------------------------------------------------------------------------
// Logs
// ---------------------------------------------------------------------------

/// A per-test log file under the target directory; its path is printed only
/// when the test fails.
pub struct TestLog {
    pub path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    pub fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs").join("wa3");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    pub fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Git
// ---------------------------------------------------------------------------

pub fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "wa3")
        .env("GIT_AUTHOR_EMAIL", "wa3@example.invalid")
        .env("GIT_COMMITTER_NAME", "wa3")
        .env("GIT_COMMITTER_EMAIL", "wa3@example.invalid")
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// The build recipe every fixture repository carries: `target/out.txt` is
/// rebuilt from `src.txt` only when it is missing or older, and each real
/// build appends a line to `target/builds.log`, so a test can tell an
/// incremental no-op from a rebuild.
const BUILD_SH: &str = r#"#!/bin/sh
set -e
if [ -f target/out.txt ] && [ target/out.txt -nt src.txt ]; then
  echo up-to-date
else
  mkdir -p target
  cat src.txt > target/out.txt
  echo built >> target/builds.log
fi
"#;

/// The recipe command that builds every repository at the workspace root
/// (dot-directories such as `.ah-parked` and `.repo` are not matched).
pub fn build_all_command() -> Vec<String> {
    vec![
        "sh".into(),
        "-c".into(),
        "for d in */; do (cd \"$d\" && sh build.sh); done".into(),
    ]
}

/// The marker planted in `repo`'s source and so in its build output.
pub fn marker(repo: &str) -> String {
    format!("WA3-MARKER-{repo}-7f3c")
}

/// Which shared-store layout a fixture workspace uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// `.git/objects/info/alternates` into a clones cache (absolute).
    Alternates,
    /// `.git -> ../.repo/projects/<name>.git`, objects in
    /// `.repo/project-objects/<name>.git`.
    LegacyRepo,
}

/// A multi-repository workspace on disk.
pub struct Workspace {
    pub base: PathBuf,
    /// The prepared workspace root (becomes the baseline).
    pub root: PathBuf,
    /// The clones cache (alternates layout): `<cache>/<repo>.git`.
    pub cache: PathBuf,
    /// The upstream repositories, by id.
    pub upstreams: BTreeMap<String, PathBuf>,
    /// Each repository's commit.
    pub commits: BTreeMap<String, String>,
    pub layout: Layout,
}

impl Workspace {
    /// Create `repos` under `base` (which must exist) in `layout`, with the
    /// clones cache at `cache`.
    pub fn create(base: &Path, cache: &Path, repos: &[&str], layout: Layout) -> Self {
        let root = base.join("workspace");
        std::fs::create_dir_all(&root).expect("root");
        std::fs::create_dir_all(cache).expect("cache");
        let mut upstreams = BTreeMap::new();
        let mut commits = BTreeMap::new();
        for repo in repos {
            let upstream = base.join("upstream").join(repo);
            std::fs::create_dir_all(&upstream).expect("upstream");
            git(&upstream, &["init", "-q", "-b", "main"]);
            std::fs::write(upstream.join("src.txt"), format!("{}\n", marker(repo))).unwrap();
            std::fs::write(upstream.join("build.sh"), BUILD_SH).unwrap();
            std::fs::write(upstream.join(".gitignore"), "target/\n").unwrap();
            git(&upstream, &["add", "."]);
            git(
                &upstream,
                &["commit", "-q", "-m", &format!("{repo} initial")],
            );
            let commit = git(&upstream, &["rev-parse", "HEAD"]);
            let dest = root.join(repo);
            match layout {
                Layout::Alternates => {
                    let bare = cache.join(format!("{repo}.git"));
                    git(
                        base,
                        &[
                            "clone",
                            "-q",
                            "--bare",
                            &path_str(&upstream),
                            &path_str(&bare),
                        ],
                    );
                    // `--shared` writes the cache's absolute object
                    // directory to `objects/info/alternates`.
                    git(
                        base,
                        &[
                            "clone",
                            "-q",
                            "--shared",
                            &path_str(&bare),
                            &path_str(&dest),
                        ],
                    );
                }
                Layout::LegacyRepo => {
                    git(
                        base,
                        &["clone", "-q", &path_str(&upstream), &path_str(&dest)],
                    );
                    let projects = root.join(".repo").join("projects");
                    let objects = root.join(".repo").join("project-objects");
                    std::fs::create_dir_all(&projects).unwrap();
                    std::fs::create_dir_all(objects.join(format!("{repo}.git"))).unwrap();
                    let project = projects.join(format!("{repo}.git"));
                    std::fs::rename(dest.join(".git"), &project).unwrap();
                    std::fs::rename(
                        project.join("objects"),
                        objects.join(format!("{repo}.git")).join("objects"),
                    )
                    .unwrap();
                    std::os::unix::fs::symlink(
                        format!("../../project-objects/{repo}.git/objects"),
                        project.join("objects"),
                    )
                    .unwrap();
                    std::os::unix::fs::symlink(
                        format!("../.repo/projects/{repo}.git"),
                        dest.join(".git"),
                    )
                    .unwrap();
                }
            }
            assert_eq!(git(&dest, &["rev-parse", "HEAD"]), commit);
            upstreams.insert(repo.to_string(), upstream);
            commits.insert(repo.to_string(), commit);
        }
        Self {
            base: base.to_path_buf(),
            root: std::fs::canonicalize(&root).unwrap(),
            cache: std::fs::canonicalize(cache).unwrap(),
            upstreams,
            commits,
            layout,
        }
    }

    /// The descriptor of this workspace for `tenant`, with the build recipe.
    pub fn descriptor(&self, tenant: &str) -> WorkspaceStartingPointDescriptor {
        WorkspaceStartingPointDescriptor {
            tenant: tenant.to_string(),
            inputs: DescriptorKeyInputs {
                source: DescriptorSource {
                    workspace: "ws_01WA3TEST".into(),
                    commit: "0".repeat(40),
                },
                commit_map: self
                    .commits
                    .iter()
                    .map(|(id, commit)| {
                        (
                            id.clone(),
                            DescriptorRepository {
                                commit: commit.clone(),
                                path: id.clone(),
                            },
                        )
                    })
                    .collect(),
                closure: self.commits.keys().cloned().collect(),
                materializer: DescriptorMaterializer {
                    id: "plain-git".into(),
                    version: "test".into(),
                    protocol_version: 1,
                },
                recipe: DescriptorRecipe {
                    commands: vec![build_all_command()],
                    environment: BTreeMap::new(),
                },
                platform: DescriptorPlatform::host(BTreeMap::new()),
            },
            incidental: IncidentalPaths {
                source_checkout: Some(self.root.clone()),
                ..IncidentalPaths::default()
            },
        }
    }
}

pub fn path_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// A fresh base directory under the target directory (not `/tmp`: the
/// session sandbox gives `/tmp` a private mount).
pub fn base_dir() -> tempfile::TempDir {
    tempfile::TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("base dir")
}

/// SHA-256 of every file, symlink target and directory name below `root`,
/// sorted by path: a checksum of a tree's content and shape.
pub fn tree_checksum(root: &Path) -> String {
    let output = Command::new("sh")
        .arg("-c")
        .arg(
            "cd \"$1\" && find . -printf '%y %p %l\\n' | LC_ALL=C sort && \
             find . -type f -print0 | LC_ALL=C sort -z | xargs -0 -r sha256sum",
        )
        .arg("sh")
        .arg(root)
        .reliable_output()
        .expect("checksum");
    assert!(output.status.success(), "checksum {}", root.display());
    let sum = Command::new("sha256sum")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child.stdin.take().unwrap().write_all(&output.stdout)?;
            child.reliable_wait_with_output()
        })
        .expect("sha256sum");
    String::from_utf8_lossy(&sum.stdout).trim().to_string()
}

// ---------------------------------------------------------------------------
// The copy-on-write stand-in
// ---------------------------------------------------------------------------

/// [`SubsetOperations`] that capture a baseline and branch an instance with
/// `cp -a --reflink=auto` into their own store, and run the finishing
/// helper's library in this process at the branch's directory. Every call
/// is recorded, in order, in `calls`.
///
/// Justification (`allowed_mocks`): the production operations run `ah`
/// (`ah snapshot create`, `ah branch create --from-snapshot`,
/// `ah branch exec … finish-subset`, `ah branch delete`), and the per-provider
/// end-to-end tests drive them on real ZFS, Btrfs and AgentHarborFS
/// (`crates/ah-rest-server/tests/wa3b_session_subsets_per_provider_e2e.rs`).
/// Every property these tests check except "the branch costs nothing" —
/// parking, verification, publication, hidden paths in the real Linux
/// sandbox, real Git in both layouts, cleanup — runs the production code
/// unchanged on a real filesystem; only the snapshot and branch steps are
/// copies.
pub struct CopyOperations {
    pub store: PathBuf,
    pub clones: Arc<AtomicUsize>,
    pub calls: Mutex<Vec<String>>,
    /// The provider the branches report (a test sets another to see a
    /// mismatched answer refused).
    pub branch_provider: Mutex<String>,
}

/// The provider name the copy stand-in reports.
pub const COPY_PROVIDER: &str = "copy-stand-in";

impl CopyOperations {
    pub fn new(store: &Path) -> Self {
        std::fs::create_dir_all(store.join("baselines")).unwrap();
        std::fs::create_dir_all(store.join("instances")).unwrap();
        Self {
            store: std::fs::canonicalize(store).unwrap(),
            clones: Arc::new(AtomicUsize::new(0)),
            calls: Mutex::new(Vec::new()),
            branch_provider: Mutex::new(COPY_PROVIDER.to_string()),
        }
    }

    /// The recorded calls so far.
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn record(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }

    fn branch_dir(&self, handle: &str) -> PathBuf {
        let name = handle.strip_prefix("branch-").unwrap_or(handle);
        self.store.join("instances").join(name)
    }

    fn copy(from: &Path, to: &Path) -> Result<(), SessionSubsetError> {
        let status = Command::new("cp")
            .args(["-a", "--reflink=auto"])
            .arg(from)
            .arg(to)
            .status()
            .map_err(|e| SessionSubsetError::Provider(e.to_string()))?;
        if status.success() {
            Ok(())
        } else {
            Err(SessionSubsetError::Provider(format!(
                "cp {} {} failed",
                from.display(),
                to.display()
            )))
        }
    }

    fn remove(&self, path: &Path) -> Result<(), SessionSubsetError> {
        assert!(
            path.starts_with(&self.store),
            "removing outside the store: {}",
            path.display()
        );
        match std::fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(SessionSubsetError::Provider(e.to_string())),
        }
    }
}

impl SubsetOperations for CopyOperations {
    fn capture(&self, name: &str, root: &Path) -> Capture {
        self.record(format!("capture {name} {}", root.display()));
        let image = self.store.join("baselines").join(name);
        match Self::copy(root, &image) {
            Ok(()) => Capture::Snapshot {
                snapshot_id: name.to_string(),
                provider: COPY_PROVIDER.to_string(),
                native: Some(image.display().to_string()),
            },
            Err(error) => Capture::NoCopyOnWrite {
                reason: error.to_string(),
            },
        }
    }

    fn snapshot_held(&self, snapshot_id: &str) -> Result<bool, SessionSubsetError> {
        Ok(self.store.join("baselines").join(snapshot_id).is_dir())
    }

    fn create_branch(
        &self,
        name: &str,
        snapshot_id: &str,
        cwd: &Path,
    ) -> Result<CreatedBranch, SessionSubsetError> {
        self.record(format!(
            "branch create {name} --from-snapshot {snapshot_id} --cwd {}",
            cwd.display()
        ));
        let root = self.branch_dir(name);
        Self::copy(&self.store.join("baselines").join(snapshot_id), &root)?;
        self.clones.fetch_add(1, Ordering::SeqCst);
        Ok(CreatedBranch {
            branch_id: format!("branch-{name}"),
            exec_path: root,
            provider: self.branch_provider.lock().unwrap().clone(),
            interpose_endpoint: None,
        })
    }

    fn finish(
        &self,
        target: FinishTarget<'_>,
        plan: &Path,
    ) -> Result<FinishSubsetReport, SessionSubsetError> {
        let root = match target {
            FinishTarget::Branch(branch) => {
                self.record(format!("branch exec {branch} -- finish-subset"));
                self.branch_dir(branch)
            }
            FinishTarget::Directory(root) => {
                self.record(format!("finish-subset --root {}", root.display()));
                root.to_path_buf()
            }
        };
        let plan = FinishSubsetPlan::read(plan)?;
        finish_subset(&root, &plan, |_, cache| {
            Err(format!(
                "the copy stand-in imports no cache ({})",
                cache.identity
            ))
        })
    }

    fn delete_branch(&self, handle: &str) -> Result<(), SessionSubsetError> {
        self.record(format!("branch delete {handle}"));
        self.remove(&self.branch_dir(handle))
    }

    fn delete_snapshot(&self, snapshot_id: &str) -> Result<(), SessionSubsetError> {
        self.record(format!("snapshot delete {snapshot_id}"));
        self.remove(&self.store.join("baselines").join(snapshot_id))
    }

    fn hosted_private_paths(&self, _baseline_root: &Path, _branch: &CreatedBranch) -> Vec<PathBuf> {
        vec![self.store.join("baselines"), self.store.join("instances")]
    }
}

// ---------------------------------------------------------------------------
// The sandbox
// ---------------------------------------------------------------------------

/// Fail the test unless this host can create the session sandbox's
/// namespaces. A WA3 test that cannot run its sandbox must not pass: it
/// fails, naming the reason, rather than skipping.
#[cfg(target_os = "linux")]
pub fn require_sandbox(log: &mut TestLog) {
    use nix::sched::{CloneFlags, unshare};
    use std::os::unix::process::CommandExt as _;
    let flags = CloneFlags::CLONE_NEWUSER
        | CloneFlags::CLONE_NEWNS
        | CloneFlags::CLONE_NEWPID
        | CloneFlags::CLONE_NEWUTS
        | CloneFlags::CLONE_NEWIPC;
    let mut probe = Command::new("sh");
    probe.args(["-c", "exit 0"]);
    // SAFETY: only unshare(2) runs in the child before exec.
    unsafe {
        probe.pre_exec(move || unshare(flags).map_err(std::io::Error::from));
    }
    match probe.status() {
        Ok(status) if status.success() => {}
        other => {
            let reason = format!("host cannot create unprivileged user namespaces: {other:?}");
            log.line(&reason);
            panic!("{reason}: the session sandbox this test needs is unavailable");
        }
    }
}

/// Run `script` with bash in `view`'s sandbox (the whole host readable, as
/// on the developer machine and in the sandbox model, so only the hidden
/// paths differ between modes) and return its stdout.
#[cfg(target_os = "linux")]
pub fn run_in_view(view: &ah_session_subset::PublishedSessionSubset, script: &str) -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    let command = sandbox_core::SessionCommand::new(["bash", "-c", script])
        .current_dir(view.session_root())
        .env("PATH", path)
        .env("HOME", view.session_root().to_string_lossy())
        .env("GIT_CONFIG_NOSYSTEM", "1");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let child = view
            .launch_first_command(
                vec![PathBuf::from("/")],
                sandbox_core::SessionNetwork::Isolated {
                    resolvable_hosts: vec![],
                },
                &command,
            )
            .await
            .expect("launch sandboxed command");
        let output = child.wait_with_output().await.expect("wait sandboxed command");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.success(),
            "sandboxed script failed ({:?}):\nstdout:\n{stdout}\nstderr:\n{}",
            output.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        stdout
    })
}

/// Bash helpers for probes: `probe NAME PATH` prints `READABLE:NAME:<content>`
/// when `PATH` (a file) can be read and `DENIED:NAME` otherwise;
/// `probe_dir NAME DIR` prints `READABLE:NAME:<entries>` when `DIR` lists
/// any entry.
pub const PROBE_HELPERS: &str = r#"
probe() {
  if out=$(cat "$2" 2>/dev/null); then echo "READABLE:$1:$out"; else echo "DENIED:$1"; fi
}
probe_dir() {
  if out=$(ls -A "$2" 2>/dev/null) && [ -n "$out" ]; then echo "READABLE:$1:$(echo $out)"; else echo "DENIED:$1"; fi
}
"#;

// ---------------------------------------------------------------------------
// Real ZFS, kept on the test dataset (`specs/Test-Filesystem.md`, "Real-ZFS
// tests stay on the test dataset"; ported from
// `crates/ah-cli/tests/common/host_zfs_isolation.rs`)
// ---------------------------------------------------------------------------

/// The ZFS test dataset (`AH_ZFS_TEST_DATASET`, else the one `just
/// create-test-filesystems` creates).
pub fn zfs_test_dataset() -> String {
    std::env::var("AH_ZFS_TEST_DATASET")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "zfs_root/AH_test_zfs/test_dataset".to_string())
}

/// The mount point of the ZFS test dataset and a client of this checkout's
/// own snapshots daemon serving it. Fails the test — never skips it — when
/// the socket is the machine-wide one, the dataset is not mounted, or the
/// daemon does not serve the dataset; each message names its remedy.
pub fn zfs_test_environment(
    log: &mut TestLog,
) -> (PathBuf, ah_fs_snapshots_daemon::client::DaemonClient) {
    let fail = |log: &mut TestLog, reason: String| -> ! {
        log.line(&reason);
        panic!("{reason}");
    };
    let socket = match ah_domain_types::test_harness::isolated_snapshots_socket() {
        Ok(socket) => socket,
        Err(reason) => fail(log, reason),
    };
    let dataset = zfs_test_dataset();
    let mounted = Command::new("zfs")
        .args(["get", "-H", "-o", "value", "mountpoint,mounted", &dataset])
        .reliable_output()
        .unwrap_or_else(|error| fail(log, format!("cannot run `zfs get`: {error}")));
    let text = String::from_utf8_lossy(&mounted.stdout);
    let mut lines = text.lines();
    let (Some(mountpoint), Some("yes")) = (lines.next(), lines.next()) else {
        fail(
            log,
            format!(
                "the ZFS test dataset {dataset} is not mounted ({}{}): run `sudo zfs mount \
                 {dataset}` or `just create-test-filesystems`",
                text.trim(),
                String::from_utf8_lossy(&mounted.stderr).trim()
            ),
        );
    };
    let mountpoint = PathBuf::from(mountpoint);
    assert!(
        !mountpoint.starts_with("/tmp"),
        "the ZFS test dataset is mounted under the private /tmp: {}",
        mountpoint.display()
    );
    let client = ah_fs_snapshots_daemon::client::DaemonClient::with_socket_path(&socket);
    if let Err(error) = client.validate_zfs_owned_protocol(&dataset) {
        fail(
            log,
            format!(
                "this checkout's snapshots daemon at {} does not serve the ZFS test dataset \
                 {dataset}: {error}; run `just start-ah-fs-snapshots-daemon`",
                socket.display()
            ),
        );
    }
    log.line(format!(
        "ZFS test dataset {dataset} at {}, daemon {}",
        mountpoint.display(),
        socket.display()
    ));
    (mountpoint, client)
}

/// The Agent Harbor snapshots (`@ah_snapshot_branch…`, `@ah_wa3_…`) outside
/// the test dataset when a test started; [`HostSnapshots::assert_none_new`]
/// fails the test if any appeared since. The test dataset's own snapshots
/// and those of its descendants and branch clones (`<test dataset>-ah_…`)
/// are left out: concurrent tests create and destroy them legitimately.
pub struct HostSnapshots {
    before: Vec<String>,
}

impl HostSnapshots {
    /// Record the host's snapshots. Fails the test when `zfs` cannot list
    /// them: a guard that sees nothing would pass vacuously.
    pub fn capture() -> Self {
        Self {
            before: host_snapshots_outside_test_dataset(),
        }
    }

    /// Fail with `hint` if a snapshot appeared outside the test dataset.
    pub fn assert_none_new(&self, hint: &str) {
        let new: Vec<String> = host_snapshots_outside_test_dataset()
            .into_iter()
            .filter(|name| !self.before.contains(name))
            .collect();
        assert!(
            new.is_empty(),
            "the test created snapshots outside the ZFS test dataset: {new:?}; {hint}"
        );
    }
}

fn host_snapshots_outside_test_dataset() -> Vec<String> {
    let test_dataset = zfs_test_dataset();
    let output = Command::new("zfs")
        .args(["list", "-H", "-t", "snapshot", "-o", "name"])
        .reliable_output()
        .unwrap_or_else(|error| panic!("cannot run `zfs list` to guard the host: {error}"));
    assert!(
        output.status.success(),
        "`zfs list` failed, so the host guard cannot see snapshots: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|name| name.contains("@ah_snapshot_branch") || name.contains("@ah_wa3_"))
        .filter(|name| {
            let dataset = name.split_once('@').map_or(*name, |(dataset, _)| dataset);
            !dataset.strip_prefix(test_dataset.as_str()).is_some_and(|rest| {
                rest.is_empty() || rest.starts_with('/') || rest.starts_with("-ah_")
            })
        })
        .map(str::to_string)
        .collect()
}

/// The ZFS datasets and snapshots whose name contains `needle` (a test's
/// own baseline or instance ids), so a test can show it left none behind.
pub fn zfs_names_containing(needle: &str) -> Vec<String> {
    let output = Command::new("zfs")
        .args(["list", "-H", "-t", "filesystem,snapshot", "-o", "name"])
        .reliable_output()
        .unwrap_or_else(|error| panic!("cannot run `zfs list`: {error}"));
    assert!(output.status.success(), "`zfs list` failed");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|name| name.contains(needle))
        .map(str::to_string)
        .collect()
}

// ---------------------------------------------------------------------------
// Shared scenarios (also run through the production operations by
// `crates/ah-rest-server/tests/wa3b_session_subsets_per_provider_e2e.rs`)
// ---------------------------------------------------------------------------

/// A request for `selection` of `baseline` on the Linux `local` backend.
pub fn request<'a>(
    session: &str,
    baseline: &str,
    selection: &[&str],
    placement: ExecutorPlacement,
) -> SessionSubsetRequest<'a> {
    SessionSubsetRequest {
        session_id: session.to_string(),
        baseline_id: baseline.to_string(),
        selection: selection.iter().map(|s| s.to_string()).collect(),
        placement,
        backend: SandboxKind::Local,
        host_os: "linux".to_string(),
        fallback: None,
        focus: None,
        cache: None,
    }
}

// ---------------------------------------------------------------------------
// e2e_wa3_two_subsets_from_one_baseline
// ---------------------------------------------------------------------------

/// Two sessions with different selections from one baseline keep warm
/// build outputs (an incremental build rebuilds nothing), park the rest, and
/// leave the baseline checksum-identical.
pub fn two_subsets(
    store: &SessionSubsetStore,
    baseline: &str,
    ws: &Workspace,
    baseline_root: &Path,
    log: &mut TestLog,
) {
    // Vacuity guard: the baseline build produced artifacts.
    for repo in ["app", "lib", "tools"] {
        let out = std::fs::read_to_string(baseline_root.join(repo).join("target/out.txt"))
            .expect("baseline output");
        assert!(out.contains(&marker(repo)));
    }
    let before = tree_checksum(baseline_root);
    let first = store
        .prepare(&request(
            "s1",
            baseline,
            &["app", "lib"],
            ExecutorPlacement::Developer,
        ))
        .unwrap();
    let second = store
        .prepare(&request(
            "s2",
            baseline,
            &["tools"],
            ExecutorPlacement::Developer,
        ))
        .unwrap();
    for (view, selected, parked) in [
        (&first, &["app", "lib"][..], &["tools"][..]),
        (&second, &["tools"][..], &["app", "lib"][..]),
    ] {
        let root = view.session_root();
        for repo in selected {
            assert!(
                root.join(repo).join("target/out.txt").exists(),
                "{repo}: warm output present"
            );
        }
        for repo in parked {
            assert!(!root.join(repo).exists() && root.join(".ah-parked").join(repo).exists());
        }
        // The incremental build in the session rebuilds nothing.
        let build = std::process::Command::new("sh")
            .args(["-c", &build_all_command()[2]])
            .current_dir(root)
            .reliable_output()
            .unwrap();
        let text = String::from_utf8_lossy(&build.stdout);
        log.line(format!("{}: {text}", view.record().session_id));
        assert!(build.status.success());
        assert_eq!(text.matches("up-to-date").count(), selected.len(), "{text}");
        for repo in selected {
            let builds =
                std::fs::read_to_string(root.join(repo).join("target/builds.log")).unwrap();
            assert_eq!(
                builds.lines().count(),
                1,
                "{repo} was built once, in the baseline"
            );
        }
        std::fs::write(root.join(selected[0]).join("session-edit.txt"), "edit").unwrap();
    }
    assert_eq!(
        tree_checksum(baseline_root),
        before,
        "the baseline is checksum-identical"
    );
    let _ = ws;
}
